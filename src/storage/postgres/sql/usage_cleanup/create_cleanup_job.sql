
            INSERT INTO usage_cleanup_jobs (
                job_id, mode, include_summary, platform, cutoff_at, batch_size, max_batches, max_rows,
                pause_ms_between_batches, status, phase, started_at, updated_at
            )
            VALUES ($1, $2, $3, $9, $4, $5, $6, $7, $8, 'queued', 'postgres', now(), now())
            ON CONFLICT DO NOTHING
            