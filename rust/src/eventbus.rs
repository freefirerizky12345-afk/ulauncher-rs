//! Event bus mirroring `ulauncher/utils/eventbus.py`.
//!
//! Python decorates bound methods at class definition time and looks them up by
//! function name. Rust has no equivalent decorator, so listeners are registered
//! explicitly with [`EventBus::on`] and identified by the same event names
//! (`"app:set_query"`, `"extensions:..."`, ...).
//!
//! Emission is synchronous and has an exception barrier: a panicking listener
//! is logged and does not stop the emitter or the remaining listeners.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

type Listener = Arc<dyn Fn(&EventPayload) + Send + Sync>;

/// Argument list passed to listeners. Most Ulauncher events carry zero, one, or
/// two positional arguments, so the payload is a small vector of JSON values.
pub type EventPayload = Vec<crate::json::Json>;

#[derive(Default)]
struct ListenerSet {
    listeners: Vec<Listener>,
}

fn registry() -> &'static Mutex<HashMap<String, ListenerSet>> {
    static REGISTRY: OnceLock<Mutex<HashMap<String, ListenerSet>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Process-wide event bus, matching Python's module-level `_listeners` dict.
#[derive(Debug, Default)]
pub struct EventBus;

impl EventBus {
    pub fn new() -> Self {
        Self
    }

    /// Join namespace and event name the way `_full_event_name` does.
    pub fn full_event_name(namespace: Option<&str>, event_name: &str) -> String {
        match namespace {
            Some(namespace) if !namespace.is_empty() => format!("{namespace}:{event_name}"),
            _ => event_name.to_string(),
        }
    }

    /// Register a listener for a fully qualified event name.
    pub fn on(&self, event_name: &str, listener: impl Fn(&EventPayload) + Send + Sync + 'static) {
        let mut registry = registry().lock().unwrap();
        registry
            .entry(event_name.to_string())
            .or_default()
            .listeners
            .push(Arc::new(listener));
    }

    /// Register a listener without arguments.
    pub fn on_simple(&self, event_name: &str, listener: impl Fn() + Send + Sync + 'static) {
        self.on(event_name, move |_payload| listener());
    }

    /// Emit an event. Listener errors are caught and logged, never propagated.
    pub fn emit(&self, event_name: &str, payload: EventPayload) {
        let listeners: Vec<Listener> = {
            let registry = registry().lock().unwrap();
            registry
                .get(event_name)
                .map(|set| set.listeners.clone())
                .unwrap_or_default()
        };
        for listener in listeners {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                listener(&payload);
            }));
            if result.is_err() {
                log::error!("Unhandled error in listener for event {event_name}");
            }
        }
    }

    pub fn emit_no_args(&self, event_name: &str) {
        self.emit(event_name, Vec::new());
    }

    /// Remove all listeners (used by tests).
    pub fn clear(&self) {
        registry().lock().unwrap().clear();
    }
}
