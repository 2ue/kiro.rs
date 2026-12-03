
            UPDATE usage_cleanup_jobs
            SET status = $3,
                phase = $4,
                processed_rows = $5,
                last_batch_rows = $6,
                batches = $7,
                remaining_rows = $8,
                matched_rows = CASE
                    WHEN $17 AND $8::bigint = 0 THEN COALESCE(matched_rows, $5)
                    ELSE matched_rows
                END,
                stop_reason = $9,
                last_error = $10,
                redis_deleted_keys = $11,
                redis_delete_commands = $12,
                redis_max_command_keys = $13,
                redis_scan_passes = $14,
                redis_used_del_fallback = $15,
                redis_pass_limit_reached = $16,
                lease_until = CASE
                    WHEN $17 THEN NULL
                    ELSE now() + ($18::bigint * interval '1 second')
                END,
                lease_owner = CASE WHEN $17 THEN NULL ELSE lease_owner END,
                finished_at = CASE WHEN $17 THEN now() ELSE NULL END,
                updated_at = now()
            WHERE job_id = $1
              AND lease_owner = $2
            RETURNING cancel_requested
            