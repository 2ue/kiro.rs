use std::collections::{BTreeSet, HashMap};

use crate::common::contracts::pricing::{ModelPricing, RemoteModelCandidate};

pub trait PricingSource: std::fmt::Debug + Send + Sync {
    fn source_url(&self) -> &'static str;
    fn remote_source(&self) -> &'static str;
    fn fallback_source(&self) -> &'static str;
    fn manual_source(&self) -> &'static str;
    fn fallback_prices(&self) -> HashMap<String, ModelPricing>;
    fn model_candidates(&self, model: &str) -> Vec<String>;
    fn sync_candidates(&self, models: Vec<String>) -> BTreeSet<String>;
    fn canonical_model(&self, model: &str) -> String;
    fn parse_prices(
        &self,
        value: &serde_json::Value,
        candidate_models: &BTreeSet<String>,
    ) -> anyhow::Result<HashMap<String, ModelPricing>>;
    fn parse_model_candidates(&self, value: &serde_json::Value) -> Vec<RemoteModelCandidate>;
}
