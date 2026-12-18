ALTER TABLE usage_records
    ADD COLUMN IF NOT EXISTS route_id BIGINT,
    ADD COLUMN IF NOT EXISTS requested_max_tokens INTEGER,
    ADD COLUMN IF NOT EXISTS downstream_stop_reason TEXT;

ALTER TABLE usage_billing
    ADD COLUMN IF NOT EXISTS request_input_tokens INTEGER,
    ADD COLUMN IF NOT EXISTS stream_response_mode TEXT,
    ADD COLUMN IF NOT EXISTS usage_candidate_path TEXT,
    ADD COLUMN IF NOT EXISTS body_usage_projection_applied BOOLEAN NOT NULL DEFAULT false,
    ADD COLUMN IF NOT EXISTS reported_cost_present BOOLEAN NOT NULL DEFAULT true,
    ADD COLUMN IF NOT EXISTS raw_cost_present BOOLEAN NOT NULL DEFAULT true;

CREATE OR REPLACE VIEW usage_records_p_claude AS
    SELECT * FROM usage_records WHERE platform='claude';
CREATE OR REPLACE VIEW usage_records_p_gemini AS
    SELECT * FROM usage_records WHERE platform='gemini';
