
            UPDATE usage_cleanup_jobs
            SET status = 'queued',
                cancel_requested = false,
                stop_reason = NULL,
                last_error = NULL,
                redis_pass_limit_reached = false,
                finished_at = NULL,
                lease_owner = NULL,
                lease_until = NULL,
                updated_at = now()
            WHERE job_id = $1
              AND status IN ('failed', 'cancelled', 'paused')
            RETURNING platform, job_id, mode, include_summary, cutoff_at, batch_size, max_batches, max_rows,
                      pause_ms_between_batches, status, phase, matched_rows,
                      remaining_rows, processed_rows, last_batch_rows, batches,
                      cancel_requested, stop_reason, last_error, redis_deleted_keys,
                      redis_delete_commands, redis_max_command_keys, redis_scan_passes,
                      redis_used_del_fallback, redis_pass_limit_reached,
                      started_at, updated_at, finished_at,
                      lease_until
            