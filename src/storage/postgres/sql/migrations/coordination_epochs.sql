CREATE TABLE IF NOT EXISTS coordination_epochs (
    scope TEXT PRIMARY KEY,
    redis_run_id TEXT NOT NULL,
    coordination_epoch TEXT NOT NULL,
    revision BIGINT NOT NULL DEFAULT 1,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS coordination_epochs_updated_at_idx
    ON coordination_epochs (updated_at DESC);

INSERT INTO coordination_epochs (
    scope,
    redis_run_id,
    coordination_epoch,
    revision,
    updated_at
)
SELECT
    'account_dispatch',
    config ->> 'redisRunId',
    config ->> 'coordinationEpoch',
    GREATEST(version, 1),
    updated_at
FROM runtime_config
WHERE id = 'account_redis_coordination_epoch'
  AND jsonb_typeof(config) = 'object'
  AND NULLIF(config ->> 'redisRunId', '') IS NOT NULL
  AND NULLIF(config ->> 'coordinationEpoch', '') IS NOT NULL
ON CONFLICT (scope) DO NOTHING;
