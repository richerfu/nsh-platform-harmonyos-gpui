//! Default-route network reachability classification and native OHOS change
//! monitoring state machine (shared with host unit tests).

use std::sync::{Mutex, Weak};

use nsh_core::platform::{Network, NetworkKind};

/// Abstracted link bearer kind mapped from OpenHarmony's `NetBearerType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Bearer {
    Wifi,
    Cellular,
    Ethernet,
    Other,
}

/// Classifies OpenHarmony default network state into [`Network`].
pub(crate) fn classify_network(
    has_default: bool,
    capabilities: Option<(&[Bearer], bool)>,
    metered: Option<bool>,
) -> Network {
    if !has_default {
        return Network::new(NetworkKind::None);
    }
    let Some((bearers, not_metered_cap)) = capabilities else {
        return Network::new(NetworkKind::Unknown).expensive(metered.unwrap_or(false));
    };
    let kind = if bearers.contains(&Bearer::Ethernet) {
        NetworkKind::Wired
    } else if bearers.contains(&Bearer::Wifi) {
        NetworkKind::Wifi
    } else if bearers.contains(&Bearer::Cellular) {
        NetworkKind::Cellular
    } else if !bearers.is_empty() {
        NetworkKind::Other
    } else {
        NetworkKind::Unknown
    };
    let expensive = metered.unwrap_or(!not_metered_cap || kind == NetworkKind::Cellular);
    Network::new(kind).expensive(expensive)
}

struct MonitorState<S> {
    last: Option<Network>,
    subscribers: Vec<Weak<S>>,
}

impl<S> Default for MonitorState<S> {
    fn default() -> Self {
        Self {
            last: None,
            subscribers: Vec::new(),
        }
    }
}

pub(crate) struct MonitorCore<S, H> {
    registration: Mutex<Option<H>>,
    state: Mutex<MonitorState<S>>,
}

impl<S, H> Default for MonitorCore<S, H> {
    fn default() -> Self {
        Self {
            registration: Mutex::new(None),
            state: Mutex::new(MonitorState::default()),
        }
    }
}

impl<S, H> MonitorCore<S, H> {
    /// Ensures the single process-wide system callback is registered without
    /// holding `self.state`.
    pub(crate) fn ensure_registered(&self, register: impl FnOnce() -> Result<H, String>) {
        let mut reg = self.registration.lock().unwrap_or_else(|e| e.into_inner());
        if reg.is_none() {
            match register() {
                Ok(handle) => *reg = Some(handle),
                Err(error) => {
                    log::warn!("OHOS default network callback registration failed: {error}");
                }
            }
        }
    }

    /// Subscribes `route`, whose runtime already saw `initial_network`.
    pub(crate) fn subscribe(
        &self,
        route: Weak<S>,
        initial_network: Network,
        is_live: impl Fn(&S) -> bool,
        probe: impl FnOnce() -> Network,
        deliver: impl Fn(&S, Network),
    ) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .subscribers
            .retain(|weak| weak.upgrade().is_some_and(|s| is_live(&s)));
        let current = probe();
        let had_subscribers = !state.subscribers.is_empty();
        if had_subscribers {
            if state.last != Some(current) {
                state.last = Some(current);
                for existing in state.subscribers.iter().filter_map(Weak::upgrade) {
                    deliver(&existing, current);
                }
            }
        } else {
            state.last = Some(current);
        }
        if let Some(new_sub) = route.upgrade()
            && is_live(&new_sub)
        {
            state.subscribers.push(route);
            if initial_network != current {
                deliver(&new_sub, current);
            }
        }
    }

    /// Publishes an OS network change callback to all live subscribers when
    /// the probed state differs from `last`.
    pub(crate) fn notify(
        &self,
        is_live: impl Fn(&S) -> bool,
        probe: impl FnOnce() -> Network,
        deliver: impl Fn(&S, Network),
    ) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state
            .subscribers
            .retain(|weak| weak.upgrade().is_some_and(|s| is_live(&s)));
        if state.subscribers.is_empty() {
            state.last = None;
            return;
        }
        let current = probe();
        if state.last == Some(current) {
            return;
        }
        state.last = Some(current);
        for subscriber in state.subscribers.iter().filter_map(Weak::upgrade) {
            deliver(&subscriber, current);
        }
    }
}
