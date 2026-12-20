//! Query history and app launch rankings, mirroring:
//! - `ulauncher/internals/query_history.py`
//! - `ulauncher/modes/apps/app_rankings.py`

use std::path::PathBuf;
use std::sync::Mutex;

use crate::data::{ConfError, JsonConvert, KeyValueConf, KeyValueSpec};
use crate::json::Json;
use crate::paths;

fn query_history_path() -> PathBuf {
    paths::state().join("query_history.json")
}

pub struct QueryHistorySpec;

impl KeyValueSpec for QueryHistorySpec {
    type Value = String;
}

pub type QueryHistory = KeyValueConf<QueryHistorySpec>;

pub fn load_query_history() -> QueryHistory {
    QueryHistory::load(query_history_path())
}

fn app_rankings_path() -> PathBuf {
    paths::state().join("app_rankings.json")
}

/// Controls decay aggressiveness.
pub const DECAY_RATE: i64 = 3;

pub struct AppRankingsSpec;

impl KeyValueSpec for AppRankingsSpec {
    type Value = f64;
}

pub type AppRankingsConf = KeyValueConf<AppRankingsSpec>;

/// Ranks apps by a recency-weighted launch score.
#[derive(Clone, Debug)]
pub struct AppRankings {
    conf: AppRankingsConf,
    ranking_cache: std::sync::Arc<Mutex<Option<Vec<String>>>>,
}

impl Default for AppRankings {
    fn default() -> Self {
        Self::new()
    }
}

impl AppRankings {
    pub fn new() -> Self {
        Self {
            conf: AppRankingsConf::new(),
            ranking_cache: std::sync::Arc::new(Mutex::new(None)),
        }
    }

    pub fn from_pairs(pairs: &[(&str, f64)]) -> Self {
        let rankings = Self::new();
        for (key, value) in pairs {
            rankings.conf.set(key, Some(*value)).unwrap();
        }
        rankings
    }

    pub fn from_conf(conf: AppRankingsConf) -> Self {
        Self {
            conf,
            ranking_cache: std::sync::Arc::new(Mutex::new(None)),
        }
    }

    pub fn load() -> Self {
        Self::from_conf(AppRankingsConf::load(app_rankings_path()))
    }

    /// `max(0, round((DECAY_RATE + 1) * sum - DECAY_RATE))` with Python's
    /// half-to-even rounding.
    pub fn total_launches(&self) -> i64 {
        let total: f64 = self.conf.values().into_iter().sum();
        let value = (DECAY_RATE as f64 + 1.0) * total - DECAY_RATE as f64;
        let rounded = round_half_even(value);
        if rounded > 0.0 {
            rounded as i64
        } else {
            0
        }
    }

    pub fn get_app_ids(&self) -> Vec<String> {
        let mut cache = self.ranking_cache.lock().unwrap();
        if let Some(cached) = cache.as_ref() {
            return cached.clone();
        }
        let ids = self.conf.sorted_keys_by_float_desc();
        *cache = Some(ids.clone());
        ids
    }

    pub fn bump(&self, app_id: &str) {
        let n = self.total_launches();
        let decay = n as f64 / (n as f64 + DECAY_RATE as f64);
        for key in self.conf.keys() {
            if let Some(value) = self.conf.get(&key) {
                let _ = self.conf.set(&key, Some(value * decay));
            }
        }
        let current = self.conf.get(app_id).unwrap_or(0.0);
        let _ = self.conf.set(app_id, Some(current + 1.0));
        *self.ranking_cache.lock().unwrap() = None;
        self.save();
    }

    pub fn get(&self, app_id: &str) -> Option<f64> {
        self.conf.get(app_id)
    }

    pub fn set(&self, app_id: &str, value: f64) -> Result<(), ConfError> {
        self.conf.set(app_id, Some(value))
    }

    pub fn remove(&self, app_id: &str) -> Option<Json> {
        *self.ranking_cache.lock().unwrap() = None;
        self.conf.remove(app_id)
    }

    pub fn save(&self) -> bool {
        self.conf.save()
    }

    pub fn conf(&self) -> &AppRankingsConf {
        &self.conf
    }

    pub fn keys(&self) -> Vec<String> {
        self.conf.keys()
    }

    pub fn len(&self) -> usize {
        self.conf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.conf.is_empty()
    }
}

impl JsonConvert for AppRankings {
    fn from_json(value: Json) -> Result<Self, ConfError> {
        let object = match value {
            Json::Object(map) => map,
            other => {
                return Err(ConfError::Convert(format!(
                    "expected an object, got {}",
                    other.type_name()
                )))
            }
        };
        let conf = AppRankingsConf::new();
        conf.update_map(&object)?;
        Ok(Self::from_conf(conf))
    }

    fn to_json(&self) -> Json {
        self.conf.to_json()
    }
}

/// Python's `round(float)` (half-to-even), returning the integral f64.
pub fn round_half_even(value: f64) -> f64 {
    if !value.is_finite() {
        return value;
    }
    let floor = value.floor();
    let diff = value - floor;
    if diff > 0.5 {
        floor + 1.0
    } else if diff < 0.5 {
        floor
    } else if (floor as i64) % 2 == 0 {
        floor
    } else {
        floor + 1.0
    }
}

/// Query history helper mirroring `QueryHistory.load().get(str(query))`.
pub fn get_last_query_result_pick(query: &str) -> Option<String> {
    load_query_history().get(query)
}

pub fn remember_query_result_pick(query: &str, result_name: &str) {
    let history = load_query_history();
    let _ = history.set(query, Some(result_name.to_string()));
    history.save();
}

/// Legacy migration helpers for rankings (`_normalize_app_rankings`).
pub fn normalize_app_rankings(old_data: &std::collections::HashMap<String, i64>) -> IndexMapAlias {
    let mut result = IndexMapAlias::new();
    for (app_id, count) in old_data {
        if *count > 0 {
            result.insert(app_id.clone(), *count as f64 / (DECAY_RATE as f64 + 1.0));
        }
    }
    result
}

pub type IndexMapAlias = indexmap::IndexMap<String, f64>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn get_app_ids_sorted_by_score() {
        let rankings =
            AppRankings::from_pairs(&[("a.desktop", 2.0), ("b.desktop", 5.0), ("c.desktop", 1.0)]);
        assert_eq!(
            rankings.get_app_ids(),
            vec!["b.desktop", "a.desktop", "c.desktop"]
        );
    }

    #[test]
    fn bump_increases_relative_score() {
        let rankings = AppRankings::from_pairs(&[("app1.desktop", 10.0), ("app2.desktop", 10.0)]);
        rankings.bump("app2.desktop");
        assert!(rankings.get("app2.desktop").unwrap() > rankings.get("app1.desktop").unwrap());
    }

    #[test]
    fn bump_updates_top_app_ids() {
        let rankings = AppRankings::from_pairs(&[("app1.desktop", 1.0), ("app2.desktop", 1.0)]);
        rankings.bump("app2.desktop");
        assert_eq!(rankings.get_app_ids(), vec!["app2.desktop", "app1.desktop"]);
    }

    #[test]
    fn decay_adapts_to_history() {
        let light_use = 2.0;
        let light = AppRankings::from_pairs(&[("a.desktop", light_use)]);
        light.bump("b.desktop");
        let light_retention = light.get("a.desktop").unwrap() / light_use;

        let heavy_use = 2048.0;
        let heavy = AppRankings::from_pairs(&[("a.desktop", heavy_use)]);
        heavy.bump("b.desktop");
        let heavy_retention = heavy.get("a.desktop").unwrap() / heavy_use;

        assert!(heavy_retention > light_retention);
    }

    #[test]
    fn total_launches_uses_half_even_rounding() {
        // round(4*sum - 3): 4*1.125-3 = 1.5 -> 2 (half-even), 4*0.625-3 = -0.5 -> 0
        let rankings = AppRankings::from_pairs(&[("a", 1.125)]);
        assert_eq!(rankings.total_launches(), 2);
        let rankings = AppRankings::from_pairs(&[("a", 0.625)]);
        assert_eq!(rankings.total_launches(), 0);
        assert_eq!(round_half_even(2.5), 2.0);
        assert_eq!(round_half_even(3.5), 4.0);
        assert_eq!(round_half_even(-0.5), 0.0);
        assert_eq!(round_half_even(-1.5), -2.0);
    }
}
