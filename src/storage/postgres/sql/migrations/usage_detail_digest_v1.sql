ALTER TABLE usage_records ADD COLUMN IF NOT EXISTS detail_digest BYTEA;

CREATE OR REPLACE VIEW usage_records_p_claude AS
    SELECT * FROM usage_records WHERE platform='claude';
CREATE OR REPLACE VIEW usage_records_p_gemini AS
    SELECT * FROM usage_records WHERE platform='gemini';
