mod backfill;
mod details;
mod main_rows;
mod query;
mod record;
mod rollup_read;

pub(super) use details::write_details;
pub(super) use main_rows::backfill_batch;
pub(in crate::storage::postgres) use main_rows::{detail_digest, upsert_batch};
pub(super) use query::require_structured_usage_backfill;
pub(super) use record::usage_record_from_structured_row;
pub(super) use rollup_read::{
    load_rollup_records, load_usage_records_by_ids, require_structured_rollup_records,
    structured_usage_select,
};

use super::*;
use crate::billing::account_billing::AccountUsageSnapshot;

fn u64_to_i64_opt(value: Option<u64>) -> Option<i64> {
    value.map(|value| i64::try_from(value).unwrap_or(i64::MAX))
}
