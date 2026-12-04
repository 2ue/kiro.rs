
            UPDATE usage_cleanup_jobs
            SET cancel_requested = true,
                status = CASE WHEN status = 'queued' THEN 'cancelled' ELSE status END,
                stop_reason = CASE
                    WHEN status = 'queued' THEN 'cancel_requested_before_start'
                    ELSE stop_reason
                END,
                finished_at = CASE WHEN status = 'queued' THEN now() ELSE finished_at END,
                lease_owner = CASE WHEN status = 'queued' THEN NULL ELSE lease_owner END,
                lease_until = CASE WHEN status = 'queued' THEN NULL ELSE lease_until END,
                updated_at = now()
            WHERE job_id = $1
              AND status IN ('queued', 'running')
            RETURNING platform, job_id, mode, include_summary, cutoff_at, batch_size, max_batches, max_rows,
                      pause_ms_between_batches, status, phase, matched_rows,
                      remaining_rows, processed_rows, last_batch_rows, batches,
                      cancel_requested, stop_reason, last_error, redis_deleted_keys,
                      redis_delete_commands, redis_max_command_keys, redis_scan_passes,
                      redis_used_del_fallback, redis_pass_limit_reached,
                      started_at, updated_at, finished_at,
                      lease_until
            