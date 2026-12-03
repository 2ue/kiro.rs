#!/usr/bin/env python3
"""Generate synthetic fixture SQL/JSON only; does not connect to a database."""
import argparse
import json
from pathlib import Path

parser = argparse.ArgumentParser()
parser.add_argument("--output", type=Path, default=Path(__file__).parent / "fixture")
args = parser.parse_args()
args.output.mkdir(parents=True, exist_ok=True)
def js(value): return json.dumps(value, ensure_ascii=False, separators=(",", ":"))
def lit(value): return "'" + value.replace("'", "''") + "'"
def jsql(value): return lit(js(value)) + "::jsonb"

# All omitted Config fields have serde defaults. Four builtin routes are explicit because
# RoutesConfig::validate requires each; no inferred account references or unsupported feature keys.
routes = [{"id": i, "prefix": prefix, "name": name, "enabled": True}
          for i, prefix, name in [(1, "", "root"), (2, "/cc", "cc"), (3, "/ha", "ha"), (4, "/na", "na")]]
config = {
    "apiKey": "synthetic-r6-request-key", "adminApiKey": "synthetic-r6-admin-key",
    "requestApiKeyPolicies": [{"apiKey": "synthetic-r6-request-key", "name": "r6-fixture-request-key",
                                "enabled": True, "allowedRoutes": []}],
    "routes": routes, "auditLogRetentionEnabled": False, "usageRecordRetentionEnabled": False,
    "runtimeConfigMigrationVersion": 2
}
accounts = [{"id": i, "name": name, "base_url": "http://127.0.0.1:9", "api_key": "synthetic-r6-upstream-" + str(i),
             "enabled": False, "overrides": {}, "notes": "R6 synthetic fixture", "priority": i}
            for i, name in [(101, "r6-fixture-account-a"), (102, "r6-fixture-account-b")]]
scenario = {"name": "r6-fixture-scenario", "description": "R6 synthetic roundtrip",
            "content": {"routes": routes, "externalAccounts": [
                {"id": 101, "routeMode": "allow_all", "routeRules": []},
                {"id": 102, "routeMode": "allow_all", "routeRules": []}]}}
model = {"model": "claude-r6-fixture-model", "display_name": "R6 Fixture Model", "description": "synthetic",
         "max_input_tokens": 64000, "max_output_tokens": 4096, "supports_prompt_caching": True,
         "supported_input_types": ["text"], "source": "manual", "listed": True}
price = {"model": model["model"], "input_cost_per_token": 0.000001, "output_cost_per_token": 0.000002,
         "cache_creation_input_token_cost": 0.00000125, "cache_read_input_token_cost": 0.0000001,
         "cache_creation_1h_input_token_cost": 0.000002, "source": "manual", "source_url": "fixture://r6"}
usages = [{"id": "r6-old-usage-" + str(i), "createdAt": "2026-12-03T00:00:00Z", "endpoint": "/cc/v1/messages",
           "stream": False, "model": model["model"], "status": "success", "usageSource": "upstream_metadata",
           "totalInputTokens": 10 + i, "compatInputTokens": 10 + i, "billableInputTokens": 10 + i,
           "outputTokens": 2, "cacheReadInputTokens": 0, "cacheCreationInputTokens": 0,
           "cacheCreation5mInputTokens": 0, "cacheCreation1hInputTokens": 0, "durationMs": 25 + i,
           "simulated": False, "externalAttempts": [], "accountId": 100 + i,
           "accountName": accounts[i-1]["name"], "routeKind": "account", "routeSubtype": "account"}
          for i in [1, 2]]
fixture = {"runtimeConfig": config, "accounts": accounts, "scenario": scenario, "manualModel": model,
           "manualPrice": price, "legacyUsageRecords": usages}
(args.output / "fixture.json").write_text(json.dumps(fixture, ensure_ascii=False, indent=2) + "\n")
sql = ["\\set ON_ERROR_STOP on", "BEGIN;",
       # Require a fresh independent DB or isolated schema; no deletes/overwrites of existing data.
       "DO $$ BEGIN IF EXISTS (SELECT 1 FROM accounts) OR EXISTS (SELECT 1 FROM usage_records) OR EXISTS (SELECT 1 FROM runtime_config) THEN RAISE EXCEPTION 'fixture requires empty isolated tables'; END IF; END $$;",
       "INSERT INTO runtime_config (id, config) VALUES ('default', " + jsql(config) + ");"]
for ac in accounts:
    sql.append("INSERT INTO accounts (id,name,base_url,api_key,enabled,overrides,notes,priority) VALUES (" + ",".join([
        str(ac["id"]),lit(ac["name"]),lit(ac["base_url"]),lit(ac["api_key"]),"false",jsql({}),lit(ac["notes"]),str(ac["priority"])]) + ");")
sql.append("SELECT setval(pg_get_serial_sequence('accounts','id'), (SELECT MAX(id) FROM accounts), true);")
sql.append("INSERT INTO route_scenarios (name,description,content) VALUES (" + ",".join([lit(scenario["name"]),lit(scenario["description"]),jsql(scenario["content"])]) + ");")
sql.append("INSERT INTO model_capabilities (model,display_name,description,max_input_tokens,max_output_tokens,supports_prompt_caching,supported_input_types,source,listed) VALUES (" + ",".join([
    lit(model["model"]),lit(model["display_name"]),lit(model["description"]),"64000","4096","true","ARRAY['text']","'manual'","true"]) + ");")
sql.append("INSERT INTO model_capabilities_sync_status (id,source,model_count) VALUES ('default','manual',1);")
sql.append("INSERT INTO model_pricing (" + ",".join(price) + ") VALUES (" + ",".join(lit(v) if isinstance(v,str) else str(v) for v in price.values()) + ");")
sql.append("INSERT INTO model_pricing_sync_status (id,source,source_url,model_count) VALUES ('default','manual','fixture://r6',1);")
for u in usages:
    sql.append("INSERT INTO usage_records (id,created_at,endpoint,stream,model,status,usage_source,total_input_tokens,compat_input_tokens,billable_input_tokens,output_tokens,cache_read_input_tokens,cache_creation_input_tokens,cache_creation_5m_input_tokens,cache_creation_1h_input_tokens,duration_ms,simulated,data,account_id,account_label,rollup_active) VALUES (" + ",".join([
        lit(u["id"]),lit(u["createdAt"]),lit(u["endpoint"]),"false",lit(u["model"]),"'success'","'upstream_metadata'",str(u["totalInputTokens"]),str(u["compatInputTokens"]),str(u["billableInputTokens"]),"2","0","0","0","0",str(u["durationMs"]),"false",jsql(u),str(u["accountId"]),lit(u["accountName"]),"false"]) + ");")
sql += ["COMMIT;", "SELECT 'fixture_counts' AS check, (SELECT count(*) FROM accounts) AS accounts, (SELECT count(*) FROM usage_records) AS legacy_usage, (SELECT count(*) FROM route_scenarios) AS scenarios, (SELECT count(*) FROM model_capabilities WHERE source='manual') AS manual_models, (SELECT count(*) FROM model_pricing WHERE source='manual') AS manual_prices;", "SELECT id, data ? 'platform' AS legacy_json_has_platform FROM usage_records ORDER BY id;"]
(args.output / "fixture.sql").write_text("\n".join(sql) + "\n")
print(json.dumps({"output":str(args.output),"accounts":2,"route_scenarios":1,"manual_models":1,"manual_prices":1,"request_keys":1,"legacy_usage":2,"db_executed":False}))
