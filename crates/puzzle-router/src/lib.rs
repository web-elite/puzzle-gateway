//! Routing engine.
//!
//! The router is pure decision logic: it receives an immutable snapshot of the
//! world (`RoutingSnapshot`) plus live counters it owns, and returns an ordered
//! plan. It performs no I/O, which is what makes every policy testable.
//!
//! Ordering rules
//! --------------
//! 1. Chain order (for an alias) is authoritative: step 1 always beats step 2.
//! 2. Within one step, the selected policy orders the eligible accounts.
//! 3. Candidates that are unhealthy, missing a required capability, or out of
//!    known quota are excluded up front and named in the decision's `reason`,
//!    so "why did this request go there?" is always answerable.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use puzzle_core::domain::{Capabilities, CapabilityNeed, ModelChain};
use puzzle_core::{Error, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutingPolicy {
    /// Lowest `priority` value first. The default: predictable and explainable.
    Priority,
    /// Rotate over eligible accounts to spread load.
    RoundRobin,
    /// Fewest concurrent requests first.
    LeastInFlight,
    /// Highest remaining quota fraction first.
    QuotaAware,
    /// Lowest observed latency first.
    LatencyAware,
    /// Prefer the account that already served this conversation.
    Affinity,
}

impl RoutingPolicy {
    pub fn as_str(&self) -> &'static str {
        match self {
            RoutingPolicy::Priority => "priority",
            RoutingPolicy::RoundRobin => "round_robin",
            RoutingPolicy::LeastInFlight => "least_in_flight",
            RoutingPolicy::QuotaAware => "quota_aware",
            RoutingPolicy::LatencyAware => "latency_aware",
            RoutingPolicy::Affinity => "affinity",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "priority" => Some(RoutingPolicy::Priority),
            "round_robin" | "round-robin" => Some(RoutingPolicy::RoundRobin),
            "least_in_flight" | "least-in-flight" => Some(RoutingPolicy::LeastInFlight),
            "quota_aware" | "quota-aware" => Some(RoutingPolicy::QuotaAware),
            "latency_aware" | "latency-aware" => Some(RoutingPolicy::LatencyAware),
            "affinity" => Some(RoutingPolicy::Affinity),
            _ => None,
        }
    }
}

/// One routable (account, model) pair.
#[derive(Debug, Clone)]
pub struct RouteCandidate {
    pub account_id: String,
    pub account_label: String,
    pub provider_id: String,
    pub provider_slug: String,
    pub model_id: String,
    pub upstream_model: String,
    pub priority: i32,
    /// Enabled *and* in a routable status.
    pub healthy: bool,
    pub capabilities: Capabilities,
    pub remaining_fraction: Option<f64>,
    pub latency_ms: Option<f64>,
    pub in_flight: u32,
}

impl RouteCandidate {
    pub fn quote(&self) -> String {
        format!(
            "{} via '{}' (priority {})",
            self.model_id, self.account_label, self.priority
        )
    }
}

/// Immutable view of the world for one routing decision.
#[derive(Debug, Clone, Default)]
pub struct RoutingSnapshot {
    pub candidates: Vec<RouteCandidate>,
    pub chains: Vec<ModelChain>,
}

impl RoutingSnapshot {
    pub fn chain(&self, alias: &str) -> Option<&ModelChain> {
        self.chains.iter().find(|chain| chain.alias == alias)
    }
}

#[derive(Debug, Clone)]
pub struct RouteRequest<'a> {
    /// Model id or chain alias as sent by the client.
    pub model: &'a str,
    pub need: CapabilityNeed,
    pub affinity_key: Option<&'a str>,
}

#[derive(Debug, Clone)]
pub struct Decision {
    pub primary: RouteCandidate,
    pub fallbacks: Vec<RouteCandidate>,
    pub policy: RoutingPolicy,
    /// Human-readable justification, persisted in the request log.
    pub reason: String,
}

impl Decision {
    pub fn candidates(&self) -> impl Iterator<Item = &RouteCandidate> {
        std::iter::once(&self.primary).chain(self.fallbacks.iter())
    }
}

#[derive(Default)]
struct RuntimeState {
    in_flight: HashMap<String, u32>,
    latency_ms: HashMap<String, f64>,
    affinity: HashMap<String, String>,
}

/// Live routing counters shared by all requests.
pub struct Router {
    policy: RoutingPolicy,
    state: Mutex<RuntimeState>,
    rotation: AtomicU64,
}

impl Router {
    pub fn new(policy: RoutingPolicy) -> Self {
        Self {
            policy,
            state: Mutex::new(RuntimeState::default()),
            rotation: AtomicU64::new(0),
        }
    }

    pub fn policy(&self) -> RoutingPolicy {
        self.policy
    }

    pub fn set_policy(&mut self, policy: RoutingPolicy) {
        self.policy = policy;
    }

    /// Produces an ordered plan for `request`.
    pub fn plan(&self, request: &RouteRequest<'_>, snapshot: &RoutingSnapshot) -> Result<Decision> {
        let chain = snapshot.chain(request.model);
        let steps: Vec<String> = match chain {
            Some(chain) => chain.steps.clone(),
            None => vec![request.model.to_string()],
        };

        let mut skipped: Vec<String> = Vec::new();
        let mut groups: Vec<Vec<RouteCandidate>> = Vec::new();

        for step in &steps {
            let mut group: Vec<RouteCandidate> = Vec::new();
            for candidate in snapshot
                .candidates
                .iter()
                .filter(|candidate| &candidate.model_id == step)
            {
                if !candidate.healthy {
                    skipped.push(format!("{} — account not routable", candidate.quote()));
                    continue;
                }
                if !candidate.capabilities.supports(&request.need) {
                    skipped.push(format!(
                        "{} — missing capability ({})",
                        candidate.quote(),
                        missing_capabilities(&candidate.capabilities, &request.need)
                    ));
                    continue;
                }
                if matches!(candidate.remaining_fraction, Some(fraction) if fraction <= 0.0) {
                    skipped.push(format!("{} — quota exhausted", candidate.quote()));
                    continue;
                }
                group.push(candidate.clone());
            }
            if group.is_empty() && chain.is_some() {
                skipped.push(format!("{step} — no eligible account"));
            }
            if !group.is_empty() {
                groups.push(group);
            }
        }

        if groups.is_empty() {
            return Err(Error::NoRoute(request.model.to_string()));
        }

        let rotation = self.rotation.fetch_add(1, Ordering::Relaxed);
        let state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for (index, group) in groups.iter_mut().enumerate() {
            order_group(
                self.policy,
                index,
                rotation,
                group,
                request.affinity_key,
                &state,
                &request.need,
            );
        }
        drop(state);

        let mut ordered: Vec<RouteCandidate> = groups.into_iter().flatten().collect();
        let primary = ordered.remove(0);

        let mut reason = format!(
            "policy={}; {} candidate(s) eligible",
            self.policy.as_str(),
            ordered.len() + 1
        );
        if let Some(chain) = chain {
            reason.push_str(&format!(
                "; chain '{}' ({} step(s), {} step(s) usable)",
                chain.steps.join(" → "),
                chain.steps.len(),
                ordered.len() + 1
            ));
        }
        reason.push_str(&format!("; chose {}", primary.quote()));
        if !ordered.is_empty() {
            let names: Vec<String> = ordered.iter().take(4).map(|c| c.quote()).collect();
            reason.push_str(&format!("; fallback(s): {}", names.join(", ")));
        }
        if !skipped.is_empty() {
            reason.push_str(&format!("; skipped: {}", skipped.join(" | ")));
        }

        Ok(Decision {
            primary,
            fallbacks: ordered,
            policy: self.policy,
            reason,
        })
    }

    /// Marks an account busy for the lifetime of the returned guard.
    pub fn begin_request(self: &Arc<Self>, account_id: &str) -> InFlightGuard {
        {
            let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
            *state.in_flight.entry(account_id.to_string()).or_insert(0) += 1;
        }
        InFlightGuard {
            router: Arc::clone(self),
            account_id: account_id.to_string(),
        }
    }

    pub fn in_flight(&self, account_id: &str) -> u32 {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.in_flight.get(account_id).copied().unwrap_or(0)
    }

    /// Exponential moving average of successful latency, in milliseconds.
    pub fn record_latency(&self, account_id: &str, latency_ms: f64) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        let entry = state
            .latency_ms
            .entry(account_id.to_string())
            .or_insert(latency_ms);
        *entry = *entry * 0.7 + latency_ms * 0.3;
    }

    pub fn latency(&self, account_id: &str) -> Option<f64> {
        let state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        state.latency_ms.get(account_id).copied()
    }

    /// Remembers which account served a conversation, for affinity routing.
    pub fn record_affinity(&self, key: &str, account_id: &str) {
        let mut state = self.state.lock().unwrap_or_else(|p| p.into_inner());
        if state.affinity.len() > 4_096 {
            state.affinity.clear();
        }
        state
            .affinity
            .insert(key.to_string(), account_id.to_string());
    }
}

pub struct InFlightGuard {
    router: Arc<Router>,
    account_id: String,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut state = self
            .router
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(count) = state.in_flight.get_mut(&self.account_id) {
            *count = count.saturating_sub(1);
        }
    }
}

fn missing_capabilities(capabilities: &Capabilities, need: &CapabilityNeed) -> String {
    let mut missing = Vec::new();
    if need.streaming && !capabilities.streaming {
        missing.push("streaming");
    }
    if need.tools && !capabilities.tools {
        missing.push("tools");
    }
    if need.images && !capabilities.images {
        missing.push("images");
    }
    if need.reasoning && !capabilities.reasoning {
        missing.push("reasoning");
    }
    missing.join(", ")
}

/// Live counters owned by the router win over the values captured in the
/// snapshot, which may already be stale by the time a plan is produced.
fn live_in_flight(state: &RuntimeState, candidate: &RouteCandidate) -> u32 {
    state
        .in_flight
        .get(&candidate.account_id)
        .copied()
        .unwrap_or(candidate.in_flight)
}

fn live_latency(state: &RuntimeState, candidate: &RouteCandidate) -> f64 {
    state
        .latency_ms
        .get(&candidate.account_id)
        .copied()
        .or(candidate.latency_ms)
        .unwrap_or(f64::MAX)
}

fn order_group(
    policy: RoutingPolicy,
    group_index: usize,
    rotation: u64,
    group: &mut [RouteCandidate],
    affinity_key: Option<&str>,
    state: &RuntimeState,
    need: &CapabilityNeed,
) {
    let _ = need;
    match policy {
        RoutingPolicy::Priority => {
            group.sort_by(|a, b| {
                a.priority
                    .cmp(&b.priority)
                    .then(live_in_flight(state, a).cmp(&live_in_flight(state, b)))
            });
        }
        RoutingPolicy::LeastInFlight => {
            group.sort_by(|a, b| {
                live_in_flight(state, a)
                    .cmp(&live_in_flight(state, b))
                    .then(a.priority.cmp(&b.priority))
            });
        }
        RoutingPolicy::QuotaAware => {
            group.sort_by(|a, b| {
                let left = a.remaining_fraction.unwrap_or(0.0);
                let right = b.remaining_fraction.unwrap_or(0.0);
                right
                    .partial_cmp(&left)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(a.priority.cmp(&b.priority))
            });
        }
        RoutingPolicy::LatencyAware => {
            group.sort_by(|a, b| {
                let left = live_latency(state, a);
                let right = live_latency(state, b);
                left.partial_cmp(&right)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(a.priority.cmp(&b.priority))
            });
        }
        RoutingPolicy::RoundRobin => {
            if group.len() > 1 {
                let offset = ((rotation as usize) + group_index) % group.len();
                group.rotate_left(offset);
            }
        }
        RoutingPolicy::Affinity => {
            if let Some(key) = affinity_key {
                if let Some(preferred) = state.affinity.get(key) {
                    if let Some(position) = group.iter().position(|c| &c.account_id == preferred) {
                        group.swap(0, position);
                    }
                }
            }
            let preferred = group[0].priority;
            let _ = preferred;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn candidate(account: &str, priority: i32) -> RouteCandidate {
        RouteCandidate {
            account_id: account.to_string(),
            account_label: account.to_string(),
            provider_id: "provider".into(),
            provider_slug: "test".into(),
            model_id: "test/model".into(),
            upstream_model: "model".into(),
            priority,
            healthy: true,
            capabilities: Capabilities {
                streaming: true,
                tools: true,
                images: false,
                reasoning: false,
            },
            remaining_fraction: Some(0.5),
            latency_ms: None,
            in_flight: 0,
        }
    }

    fn request(model: &str) -> RouteRequest<'_> {
        RouteRequest {
            model,
            need: CapabilityNeed::default(),
            affinity_key: None,
        }
    }

    fn snapshot(candidates: Vec<RouteCandidate>) -> RoutingSnapshot {
        RoutingSnapshot {
            candidates,
            chains: vec![],
        }
    }

    #[test]
    fn priority_picks_the_lowest_number_and_keeps_the_rest_as_fallbacks() {
        let router = Router::new(RoutingPolicy::Priority);
        let plan = router
            .plan(
                &request("test/model"),
                &snapshot(vec![
                    candidate("slow", 50),
                    candidate("fast", 1),
                    candidate("middle", 10),
                ]),
            )
            .unwrap();
        assert_eq!(plan.primary.account_id, "fast");
        let fallbacks: Vec<_> = plan
            .fallbacks
            .iter()
            .map(|c| c.account_id.as_str())
            .collect();
        assert_eq!(fallbacks, vec!["middle", "slow"]);
        assert!(plan.reason.contains("policy=priority"));
    }

    #[test]
    fn chain_order_beats_account_priority() {
        let router = Router::new(RoutingPolicy::Priority);
        let mut second = candidate("secondary", 1);
        second.model_id = "other/model".into();
        let snapshot = RoutingSnapshot {
            candidates: vec![candidate("primary", 99), second],
            chains: vec![ModelChain::new(
                "user",
                "coding-auto",
                vec!["test/model".into(), "other/model".into()],
            )],
        };
        let plan = router.plan(&request("coding-auto"), &snapshot).unwrap();
        assert_eq!(plan.primary.account_id, "primary");
        assert_eq!(plan.primary.model_id, "test/model");
        assert_eq!(plan.fallbacks.len(), 1);
        assert!(plan.reason.contains("chain 'test/model → other/model'"));
    }

    #[test]
    fn missing_capabilities_are_skipped_and_explained() {
        let router = Router::new(RoutingPolicy::Priority);
        let mut text_only = candidate("text-only", 1);
        text_only.capabilities.tools = false;
        let plan = router
            .plan(
                &RouteRequest {
                    model: "test/model",
                    need: CapabilityNeed {
                        tools: true,
                        ..Default::default()
                    },
                    affinity_key: None,
                },
                &snapshot(vec![text_only, candidate("tool-capable", 5)]),
            )
            .unwrap();
        assert_eq!(plan.primary.account_id, "tool-capable");
        assert!(plan.reason.contains("missing capability (tools)"));
    }

    #[test]
    fn exhausted_quota_is_skipped_and_no_route_is_an_error() {
        let router = Router::new(RoutingPolicy::Priority);
        let mut empty = candidate("empty", 1);
        empty.remaining_fraction = Some(0.0);
        let error = router
            .plan(&request("test/model"), &snapshot(vec![empty]))
            .expect_err("no eligible candidate");
        assert!(matches!(error, Error::NoRoute(_)));
    }

    #[test]
    fn round_robin_rotates_between_eligible_accounts() {
        let router = Router::new(RoutingPolicy::RoundRobin);
        let snapshot = snapshot(vec![
            candidate("a", 1),
            candidate("b", 1),
            candidate("c", 1),
        ]);
        let mut seen = Vec::new();
        for _ in 0..3 {
            seen.push(
                router
                    .plan(&request("test/model"), &snapshot)
                    .unwrap()
                    .primary
                    .account_id,
            );
        }
        seen.sort();
        assert_eq!(seen, vec!["a", "b", "c"]);
    }

    #[test]
    fn quota_aware_prefers_the_account_with_most_remaining() {
        let router = Router::new(RoutingPolicy::QuotaAware);
        let mut low = candidate("low", 1);
        low.remaining_fraction = Some(0.05);
        let mut high = candidate("high", 9);
        high.remaining_fraction = Some(0.9);
        let plan = router
            .plan(&request("test/model"), &snapshot(vec![low, high]))
            .unwrap();
        assert_eq!(plan.primary.account_id, "high");
    }

    #[test]
    fn least_in_flight_respects_live_counters() {
        let router = Arc::new(Router::new(RoutingPolicy::LeastInFlight));
        let snapshot = snapshot(vec![candidate("busy", 1), candidate("idle", 5)]);
        let _guard = router.begin_request("busy");
        let plan = router.plan(&request("test/model"), &snapshot).unwrap();
        assert_eq!(plan.primary.account_id, "idle");
        assert_eq!(router.in_flight("busy"), 1);
        drop(_guard);
        assert_eq!(router.in_flight("busy"), 0);
    }

    #[test]
    fn affinity_keeps_a_conversation_on_its_account() {
        let router = Router::new(RoutingPolicy::Affinity);
        router.record_affinity("conversation-1", "b");
        let plan = router
            .plan(
                &RouteRequest {
                    model: "test/model",
                    need: CapabilityNeed::default(),
                    affinity_key: Some("conversation-1"),
                },
                &snapshot(vec![candidate("a", 1), candidate("b", 9)]),
            )
            .unwrap();
        assert_eq!(plan.primary.account_id, "b");
    }

    #[test]
    fn unhealthy_accounts_are_never_selected() {
        let router = Router::new(RoutingPolicy::Priority);
        let mut broken = candidate("broken", 1);
        broken.healthy = false;
        let plan = router
            .plan(
                &request("test/model"),
                &snapshot(vec![broken, candidate("ok", 2)]),
            )
            .unwrap();
        assert_eq!(plan.primary.account_id, "ok");
        assert!(plan.reason.contains("account not routable"));
    }

    #[test]
    fn latency_ewma_is_tracked_per_account() {
        let router = Router::new(RoutingPolicy::LatencyAware);
        router.record_latency("a", 100.0);
        router.record_latency("a", 200.0);
        let value = router.latency("a").unwrap();
        assert!(value > 100.0 && value < 200.0);
    }
}
