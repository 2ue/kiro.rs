
            UPDATE usage_cleanup_jobs
            SET status = 'running',
                lease_owner = $2,
                lease_until = now() + ($3::bigint * interval '1 second'),
                updated_at = now()
            WHERE job_id = $1
              AND (
                    status = 'queued'
                    OR (status = 'running' AND (lease_until IS NULL OR lease_until < now()))
              )
            RETURNING platform, job_id, mode, include_summary, cutoff_at, batch_size, max_batches, max_rows,
                      pause_ms_between_batches, status, phase, matched_rows,
                      remaining_rows, processed_rows, last_batch_rows, batches,
                      cancel_requested, stop_reason, last_error, redis_deleted_keys,
                      redis_delete_commands, redis_max_command_keys, redis_scan_passes,
                      redis_used_del_fallback, redis_pass_limit_reached,
                      started_at, updated_at, finished_at,
                      lease_until
            