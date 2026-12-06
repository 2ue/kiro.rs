-- Stop every newer-version runtime-config writer before executing this cleanup.
-- Run on the deployment's current authoritative DB, not an old exported config.
-- Redirect the returned before/after snapshot to a private 0600 backup file.
-- Only the new item is removed, from defaults and each explicit route override.
-- Row locking derives the patch from the latest committed config; all other fields
-- (including rules, pool scope, handling fees, accounts and route settings) survive.
BEGIN;
CREATE FUNCTION pg_temp.remove_integer_output_constraint()
RETURNS jsonb LANGUAGE plpgsql AS $$
DECLARE
    before_config jsonb;
    after_config jsonb;
    old_version bigint;
    route_prefix text;
BEGIN
    SELECT config, version INTO before_config, old_version
      FROM runtime_config WHERE id = 'default' FOR UPDATE;
    IF NOT FOUND THEN RAISE EXCEPTION 'runtime_config default row missing'; END IF;
    after_config := before_config;
    IF jsonb_typeof(after_config #> '{promptInjection,defaults}') = 'object' THEN
        after_config := after_config #- '{promptInjection,defaults,integerOutputConstraint}';
    END IF;
    IF jsonb_typeof(after_config #> '{promptInjection,pathOverrides}') = 'object' THEN
        FOR route_prefix IN SELECT jsonb_object_keys(after_config #> '{promptInjection,pathOverrides}') LOOP
            IF jsonb_typeof(after_config #> ARRAY['promptInjection','pathOverrides',route_prefix]) = 'object' THEN
                after_config := after_config #- ARRAY['promptInjection','pathOverrides',route_prefix,'integerOutputConstraint'];
            END IF;
        END LOOP;
    END IF;
    IF after_config IS DISTINCT FROM before_config THEN
        UPDATE runtime_config SET config = after_config, version = old_version + 1, updated_at = now()
          WHERE id = 'default';
    END IF;
    RETURN jsonb_build_object('before',before_config,'after',after_config,
      'beforeVersion',old_version,'afterVersion',old_version + CASE WHEN after_config IS DISTINCT FROM before_config THEN 1 ELSE 0 END);
END;
$$;
SELECT pg_temp.remove_integer_output_constraint();
COMMIT;
