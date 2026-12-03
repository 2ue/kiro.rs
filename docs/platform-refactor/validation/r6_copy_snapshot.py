#!/usr/bin/env python3
"""Read-only R6 data/schema snapshots; provenance and config roundtrips are separate."""
import argparse
import datetime
import hashlib
import json
import os
import re
import signal
import subprocess
import sys
import threading
import urllib.parse

TABLES = ("accounts", "usage_records")
MARKERS = (b"__R6_META__", b"__R6_ACCOUNTS__", b"__R6_USAGE__", b"__R6_END__")
PG_FIELDS = (
    "PGHOST PGHOSTADDR PGPORT PGDATABASE PGUSER PGPASSWORD PGPASSFILE PGSERVICE PGSERVICEFILE "
    "PGOPTIONS PGAPPNAME PGSSLMODE PGREQUIRESSL PGSSLCOMPRESSION PGSSLCERT PGSSLKEY "
    "PGSSLROOTCERT PGSSLCRL PGSSLCRLDIR PGSSLSNI PGREQUIREPEER PGCHANNELBINDING PGGSSENCMODE "
    "PGKRBSRVNAME PGGSSLIB PGTARGETSESSIONATTRS PGLOADBALANCEHOSTS PGSSLNEGOTIATION "
    "PGREQUIREAUTH PGDATESTYLE PGTZ PGCLIENTENCODING PGCONNECT_TIMEOUT").split()


class SnapshotError(ValueError):
    pass

def sql_for(schema, timeout):
    q = '"' + schema + '"'
    return f"""\\set ON_ERROR_STOP on
BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY;
SET LOCAL statement_timeout = '{timeout}s';
SET LOCAL row_security = off;
SET LOCAL search_path = {q}, pg_catalog;
SET LOCAL timezone = 'UTC';
SET LOCAL datestyle = 'ISO, YMD';
SET LOCAL intervalstyle = 'postgres';
SET LOCAL extra_float_digits = 3;
\\echo __R6_META__
SELECT jsonb_build_object(
  'pg_version', current_setting('server_version_num'),
  'database', current_database(), 'schema', current_schema(),
  'columns', (SELECT jsonb_object_agg(t.name, COALESCE((
    SELECT jsonb_build_object('type', format_type(a.atttypid, a.atttypmod),
      'not_null', a.attnotnull, 'default', pg_get_expr(d.adbin, d.adrelid))
    FROM pg_attribute a LEFT JOIN pg_attrdef d
      ON d.adrelid=a.attrelid AND d.adnum=a.attnum
    WHERE a.attrelid=to_regclass(t.name) AND a.attname='platform'
      AND a.attnum>0 AND NOT a.attisdropped), 'null'::jsonb))
    FROM (VALUES ('accounts'), ('usage_records')) t(name)),
  'accounts_claude_check', EXISTS (SELECT 1 FROM pg_constraint
    WHERE conrelid='accounts'::regclass AND contype='c' AND convalidated
      AND pg_get_constraintdef(oid)='CHECK ((platform = ''claude''::text))'),
  'usage_platform_index', EXISTS (SELECT 1 FROM pg_index i
    JOIN pg_class c ON c.oid=i.indexrelid JOIN pg_am am ON am.oid=c.relam
    WHERE i.indrelid='usage_records'::regclass AND i.indisvalid AND i.indisready
      AND am.amname='btree' AND i.indnkeyatts=2 AND i.indpred IS NULL
      AND i.indexprs IS NULL AND (SELECT array_agg(a.attname::text ORDER BY k.n)
        FROM unnest(i.indkey) WITH ORDINALITY k(num,n)
        JOIN pg_attribute a ON a.attrelid=i.indrelid AND a.attnum=k.num
        WHERE k.n<=i.indnkeyatts)=ARRAY['platform','created_at']),
  'non_claude', jsonb_build_object(
    'accounts', (SELECT count(*) FROM accounts a
      WHERE to_jsonb(a) ? 'platform' AND (to_jsonb(a)->>'platform') IS DISTINCT FROM 'claude'),
    'usage_records', (SELECT count(*) FROM usage_records u
      WHERE to_jsonb(u) ? 'platform' AND (to_jsonb(u)->>'platform') IS DISTINCT FROM 'claude')));
\\echo __R6_ACCOUNTS__
COPY (SELECT (to_jsonb(r)-'platform')::text FROM accounts r ORDER BY id) TO STDOUT;
\\echo __R6_USAGE__
COPY (SELECT (to_jsonb(r)-'platform')::text FROM usage_records r ORDER BY id) TO STDOUT;
\\echo __R6_END__
COMMIT;
"""

def connection_env(dsn, timeout):
    try:
        uri = urllib.parse.urlsplit(dsn)
        if (uri.scheme not in ("postgres", "postgresql") or "#" in dsn or
                not uri.username or not uri.hostname or not uri.path.startswith("/") or
                not uri.path[1:] or "/" in uri.path[1:] or re.search(r"\s", dsn)):
            raise ValueError()
        def decode(value):
            if re.search(r"%(?![0-9A-Fa-f]{2})", value):
                raise ValueError()
            value = urllib.parse.unquote(value, errors="strict")
            if any(ord(c) < 32 or ord(c) == 127 for c in value):
                raise ValueError()
            return value
        port = uri.port if uri.port is not None else 5432
        if not 1 <= port <= 65535:
            raise ValueError()
        fields = dict(PGHOST=decode(uri.hostname), PGPORT=str(port), PGUSER=decode(uri.username),
                      PGPASSWORD=decode(uri.password or ""), PGDATABASE=decode(uri.path[1:]),
                      PGPASSFILE="/dev/null", PGCLIENTENCODING="UTF8")
        if (not fields["PGHOST"] or "," in fields["PGHOST"] or
                not fields["PGUSER"] or not fields["PGDATABASE"]):
            raise ValueError()
        mapping = {"sslmode": "PGSSLMODE", "options": "PGOPTIONS",
                   "application_name": "PGAPPNAME", "connect_timeout": "PGCONNECT_TIMEOUT",
                   "sslcert": "PGSSLCERT", "sslkey": "PGSSLKEY", "sslrootcert": "PGSSLROOTCERT",
                   "sslcrl": "PGSSLCRL", "sslcrldir": "PGSSLCRLDIR"}
        seen = set()
        for pair in uri.query.split("&") if uri.query else ():
            key, separator, value = pair.partition("=")
            key, value = decode(key), decode(value)
            if (not separator or key not in mapping or key in seen or
                    not value and key not in ("options", "application_name")):
                raise ValueError()
            seen.add(key)
            fields[mapping[key]] = value
        if fields.get("PGSSLMODE") and fields["PGSSLMODE"] not in (
                "disable", "allow", "prefer", "require", "verify-ca", "verify-full"):
            raise ValueError()
        limit = fields.get("PGCONNECT_TIMEOUT", str(min(timeout, 30)))
        if not re.fullmatch(r"[0-9]+", limit) or int(limit) < 1:
            raise ValueError()
        fields["PGCONNECT_TIMEOUT"] = str(min(int(limit), timeout, 30))
        return {key: value for key, value in fields.items() if value}
    except (ValueError, UnicodeError):
        raise SnapshotError("PostgreSQL URI 无效或选项不受支持；连接详情已隐藏") from None


def capture(args):
    if not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]{0,62}", args.schema):
        raise SnapshotError("schema 必须是 1–63 位 ASCII PostgreSQL 标识符")
    if not re.fullmatch(r"[A-Za-z_][A-Za-z0-9_]*", args.dsn_env):
        raise SnapshotError("DSN 环境变量名称无效")
    if not re.fullmatch(r"[A-Za-z0-9_.-]{1,128}", args.source_id):
        raise SnapshotError("source-id 只能包含字母、数字、下划线、点和连字符")
    if args.timeout < 1 or args.timeout > 86400:
        raise SnapshotError("timeout 必须介于 1 与 86400 秒")
    if os.path.lexists(args.output):
        raise SnapshotError("报告路径已存在，拒绝覆盖")
    dsn = os.environ.get(args.dsn_env)
    if not dsn:
        raise SnapshotError("指定的 DSN 环境变量未设置或为空")
    fields = connection_env(dsn, args.timeout)
    env = {key: value for key, value in os.environ.items()
           if not key.startswith("PG") and key != args.dsn_env}
    env.update(fields)
    command = ["psql", "-X", "-q", "-A", "-t", "-w", "-v", "ON_ERROR_STOP=1"]
    if args.docker_container:
        if not re.fullmatch(r"[A-Za-z0-9_][A-Za-z0-9_.-]{0,127}", args.docker_container):
            raise SnapshotError("Docker 容器名称无效")
        flags = [part for name in fields for part in ("--env", name)]
        unset = " ".join(name for name in PG_FIELDS if name not in fields)
        wrapper = 'unset ' + unset + '; exec psql "$@"'
        command = (["docker", "exec", "-i"] + flags +
                   [args.docker_container, "sh", "-c", wrapper, "r6-psql"] + command[1:])
    state = {"meta": None, "phase": -1, "error": False}
    digests = {table: hashlib.sha256() for table in TABLES}
    counts = {table: 0 for table in TABLES}
    try:
        process = subprocess.Popen(command, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                   stderr=subprocess.DEVNULL, env=env, start_new_session=True)
    except OSError:
        raise SnapshotError("无法启动 psql 或 Docker 客户端") from None

    def read_output():
        try:
            for line in process.stdout:
                token = line.rstrip(b"\r\n")
                if token in MARKERS:
                    phase = MARKERS.index(token)
                    if phase != state["phase"] + 1:
                        raise ValueError()
                    state["phase"] = phase
                elif state["phase"] == 0 and state["meta"] is None:
                    state["meta"] = json.loads(line)
                elif state["phase"] in (1, 2):
                    table = TABLES[state["phase"] - 1]
                    digests[table].update(line)
                    counts[table] += 1
                else:
                    raise ValueError()
        except Exception:
            state["error"] = True
        finally:
            process.stdout.close()

    reader = threading.Thread(target=read_output, daemon=True)
    reader.start()
    try:
        process.stdin.write(sql_for(args.schema, args.timeout).encode())
        process.stdin.close()
        code = process.wait(timeout=args.timeout)
    except (subprocess.TimeoutExpired, OSError):
        os.killpg(process.pid, signal.SIGKILL)
        process.wait()
        raise SnapshotError("快照超时或客户端失败；未写报告，连接详情已隐藏") from None
    finally:
        reader.join(timeout=5)
    if code or reader.is_alive() or state["error"] or state["phase"] != 3 or not state["meta"]:
        raise SnapshotError("只读事务未完整成功；未写报告，连接详情已隐藏")
    if state["meta"].get("schema") != args.schema:
        raise SnapshotError("实际 schema 与请求 schema 不一致；未写报告")
    report = {"format": "r6-copy-snapshot-v1", "source_id": args.source_id,
              "captured_at": datetime.datetime.now(datetime.timezone.utc).isoformat(),
              "meta": state["meta"], "tables": {
                  table: {"rows": counts[table], "sha256": digests[table].hexdigest()}
                  for table in TABLES}}
    fd = os.open(args.output, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    try:
        with os.fdopen(fd, "w", encoding="utf-8") as output:
            os.fchmod(output.fileno(), 0o600)
            json.dump(report, output, ensure_ascii=False, indent=2)
            output.write("\n")
            output.flush()
            os.fsync(output.fileno())
    except Exception:
        os.unlink(args.output)
        raise
    print("快照完成：仅保存摘要与 schema 元数据；未执行迁移。")

def load_report(path):
    with open(path, "rb") as source:
        data = source.read(1024 * 1024 + 1)
    if len(data) > 1024 * 1024:
        raise SnapshotError("报告超过 1 MiB")
    report = json.loads(data)
    if report.get("format") != "r6-copy-snapshot-v1":
        raise SnapshotError("报告格式不匹配")
    if not isinstance(report.get("source_id"), str) or not re.fullmatch(
            r"[A-Za-z0-9_.-]{1,128}", report["source_id"]):
        raise SnapshotError("报告 source_id 无效")
    stamp = datetime.datetime.fromisoformat(report["captured_at"])
    if stamp.utcoffset() != datetime.timedelta(0):
        raise SnapshotError("报告时间必须为 UTC")
    meta = report["meta"]
    if not isinstance(meta, dict) or any(
            not isinstance(meta.get(key), str) or not meta[key]
            for key in ("database", "schema", "pg_version")):
        raise SnapshotError("报告数据库元数据无效")
    if any(type(meta.get(key)) is not bool for key in
           ("accounts_claude_check", "usage_platform_index")):
        raise SnapshotError("报告约束或索引元数据无效")
    for table in TABLES:
        column = meta["columns"][table]
        if column is not None and (not isinstance(column, dict) or
                set(column) != {"type", "default", "not_null"} or
                type(column.get("not_null")) is not bool or
                not isinstance(column.get("type"), str) or
                column.get("default") is not None and not isinstance(column["default"], str)):
            raise SnapshotError("报告列元数据无效")
        value = meta["non_claude"][table]
        if type(value) is not int or value < 0:
            raise SnapshotError("报告非 Claude 计数无效")
    for table in TABLES:
        item = report["tables"][table]
        if type(item["rows"]) is not int or item["rows"] < 0:
            raise SnapshotError("报告行数无效")
        if not re.fullmatch(r"[a-f0-9]{64}", item["sha256"]):
            raise SnapshotError("报告 SHA256 无效")
    return report

def compare(args):
    before, after = load_report(args.before), load_report(args.after)
    violations = []
    if (os.path.realpath(args.before) == os.path.realpath(args.after) or
            datetime.datetime.fromisoformat(after["captured_at"]) <=
            datetime.datetime.fromisoformat(before["captured_at"])):
        violations.append("必须使用先后两次独立捕获的 before/after 报告")
    if before["source_id"] != after["source_id"]:
        violations.append("source_id 不一致")
    for key in ("database", "schema", "pg_version"):
        if not before["meta"].get(key) or before["meta"].get(key) != after["meta"].get(key):
            violations.append("数据库元数据不一致：" + key)
    for table in TABLES:
        for key in ("rows", "sha256"):
            if before["tables"][table][key] != after["tables"][table][key]:
                violations.append(table + " 迁移前后不一致：" + key)
        column = after["meta"].get("columns", {}).get(table)
        if not isinstance(column, dict) or column != {
                "type": "text", "not_null": True, "default": "'claude'::text"}:
            violations.append(table + ".platform 必须是 TEXT NOT NULL DEFAULT 'claude'")
        non_claude = after["meta"].get("non_claude", {}).get(table)
        if type(non_claude) is not int or non_claude != 0:
            violations.append(table + " 的非 Claude 或 NULL 平台行数不是 0")
    for key, label in (("accounts_claude_check", "accounts 仅 Claude 的已验证 CHECK"),
                       ("usage_platform_index", "usage_records 有效且 ready 的平台时间索引")):
        if after["meta"].get(key) is not True:
            violations.append("缺少：" + label)
    if violations:
        for violation in violations:
            print("违例：" + violation, file=sys.stderr)
        return 1
    print("数据与 schema 对照通过；来源证明、配置包往返和完整 R6 验收须另行验证。")
    return 0

def main():
    parser = argparse.ArgumentParser(description=__doc__)
    actions = parser.add_subparsers(dest="action", required=True)
    take = actions.add_parser("capture", help="只读事务采集摘要，不执行迁移")
    take.add_argument("--dsn-env", required=True, help="已有 DSN 的环境变量名称，值不进入 argv")
    take.add_argument("--source-id", required=True, help="非敏感来源标签；不是来源证明")
    take.add_argument("--schema", required=True)
    take.add_argument("--output", required=True, help="新报告路径，mode 600，拒绝覆盖")
    take.add_argument("--docker-container", help="在已有容器内运行 psql")
    take.add_argument("--timeout", type=int, default=300, help="客户端等待及单语句超时秒数，默认 300")
    diff = actions.add_parser("compare", help="比较两份本工具报告")
    diff.add_argument("--before", required=True)
    diff.add_argument("--after", required=True)
    args = parser.parse_args()
    try:
        return compare(args) if args.action == "compare" else capture(args) or 0
    except SnapshotError as error:
        print("失败：" + str(error), file=sys.stderr)
    except (ValueError, OSError, KeyError, TypeError, AttributeError):
        print("失败：文件、客户端或报告无效；连接详情已隐藏", file=sys.stderr)
    return 2


if __name__ == "__main__":
    sys.exit(main())
