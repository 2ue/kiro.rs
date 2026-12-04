ALTER TABLE usage_cleanup_jobs ADD COLUMN IF NOT EXISTS platform TEXT;
ALTER TABLE usage_cleanup_jobs DROP CONSTRAINT IF EXISTS usage_cleanup_jobs_platform_check;
ALTER TABLE usage_cleanup_jobs ADD CONSTRAINT usage_cleanup_jobs_platform_check CHECK (platform IS NULL OR platform IN ('claude', 'gemini'));
