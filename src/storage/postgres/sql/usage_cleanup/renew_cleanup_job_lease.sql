
            UPDATE usage_cleanup_jobs
            SET lease_until = now() + ($3::bigint * interval '1 second'),
                updated_at = now()
            WHERE job_id = $1
              AND lease_owner = $2
              AND status = 'running'
            RETURNING cancel_requested
            