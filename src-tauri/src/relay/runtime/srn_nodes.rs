//! Which SpaceRing node this Host logs in to, and which nodes a Device is
//! told to try.
//!
//! Every Host ranks the nodes of a region with weighted rendezvous hashing
//! over its own host id, so the same Host always lands on the same node,
//! load spreads by weight, and a node going away only moves the Hosts that
//! were on it — each to its own second choice, so they scatter instead of
//! piling onto one neighbour. Only the Host computes the order; Devices
//! receive it already ranked in their relay list.
//!
//! Everything here is pure: no I/O, and the clock is passed in (the only
//! randomness is how long a drained node left alone waits).

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use codeg_relay_proto::{LinkRelay, RegionNode, RegionsConfig, DEVICE_RELAYS_MAX, HRW_CONTEXT};
use rand::Rng;
use sha2::{Digest, Sha256};

use crate::relay::link::LOGIN_ATTEMPT_TIMEOUT;

/// A node that has a usable token in hand and does not reach `ready`
/// within this long counts as failed for the round. Longer than one whole
/// login attempt (dial, then `hello` to `ready`), so a slow but working
/// network is never cut off in the middle of a login; the time starts with
/// the token rather than with the dial because the runtime only sees the
/// link's states, and a node that never answers the dial must fail too.
pub const NODE_READY_TIMEOUT: Duration = Duration::from_secs(LOGIN_ATTEMPT_TIMEOUT.as_secs() + 5);
/// A region switch that does not reach `ready` on the new region within
/// this long is abandoned: the new region's first node gets its whole
/// [`NODE_READY_TIMEOUT`].
pub const REGION_SWITCH_TIMEOUT: Duration = Duration::from_secs(NODE_READY_TIMEOUT.as_secs() + 10);
/// A drained node is skipped for at least this long, even when its grace is
/// shorter, so an upgrading node is not retried while it restarts — as
/// long as another node is there to take the Host.
pub const DRAIN_SKIP_MIN: Duration = Duration::from_secs(120);
/// With no other node to go to, a drained one is tried again this long,
/// plus a random part of up to [`DRAIN_ALONE_JITTER`], after its last
/// `drain`: while it drains it refuses again, and once it restarts the Host
/// is back without waiting out [`DRAIN_SKIP_MIN`] — and not at the same
/// moment as every other Host the node drained.
pub const DRAIN_ALONE_RETRY: Duration = Duration::from_secs(5);
pub const DRAIN_ALONE_JITTER: Duration = Duration::from_secs(10);

/// Device relay ids of SpaceRing nodes are `srn-<nodeId>`.
const SRN_RELAY_ID_PREFIX: &str = "srn-";
/// Entries of the selected region in a Device's relay list.
const SELECTED_REGION_RELAYS: usize = 3;
/// Entries of every other (non-retired) region in a Device's relay list.
const OTHER_REGION_RELAYS: usize = 2;

/// 2^64, exactly representable as an f64.
const TWO_POW_64: f64 = 18_446_744_073_709_551_616.0;

/// The rendezvous hash of one (host, node) pair: the first 8 bytes,
/// big-endian, of SHA-256(context || hostId || "\n" || nodeId).
fn hrw_x(host_id: &str, node_id: &str) -> u64 {
    let mut hasher = Sha256::new();
    hasher.update(HRW_CONTEXT.as_bytes());
    hasher.update(host_id.as_bytes());
    hasher.update(b"\n");
    hasher.update(node_id.as_bytes());
    let digest = hasher.finalize();
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(first)
}

/// `weight / -ln(u)` with `u = (x + 0.5) / 2^64`. `-ln(u)` is an Exp(1)
/// draw, so the node with the highest score wins with probability
/// proportional to its weight.
fn hrw_score(x: u64, weight: u32) -> f64 {
    let u = (x as f64 + 0.5) / TWO_POW_64;
    // For x close to 2^64 the sum rounds up to 2^64 and `u` becomes exactly
    // 1; clamping keeps the score finite and positive instead of dividing
    // by -0.0.
    let d = (-u.ln()).max(f64::MIN_POSITIVE);
    f64::from(weight) / d
}

#[derive(Debug, Clone, Copy)]
struct Ranked<'a> {
    node: &'a RegionNode,
    x: u64,
    /// Only meaningful when the weights differ.
    score: f64,
}

/// Highest first. With equal weights the score is a monotonic function of
/// `x`, so `x` is compared directly: integer comparison gives the same
/// order on every platform, whatever its `ln`. Ties go to the smaller id.
fn rank_cmp(a: &Ranked<'_>, b: &Ranked<'_>, equal_weights: bool) -> Ordering {
    let by_rank = if equal_weights {
        b.x.cmp(&a.x)
    } else {
        b.score.total_cmp(&a.score)
    };
    by_rank.then_with(|| a.node.id.cmp(&b.node.id))
}

/// Weighted rendezvous order of a region's nodes for this host (highest
/// score first; equal weights compare `x` without floats; ties by id).
pub fn node_order<'a>(host_id: &str, nodes: &'a [RegionNode]) -> Vec<&'a RegionNode> {
    let equal_weights = nodes
        .windows(2)
        .all(|pair| pair[0].weight == pair[1].weight);
    let mut ranked: Vec<Ranked<'a>> = nodes
        .iter()
        .map(|node| {
            let x = hrw_x(host_id, &node.id);
            let score = if equal_weights {
                0.0
            } else {
                hrw_score(x, node.weight)
            };
            Ranked { node, x, score }
        })
        .collect();
    ranked.sort_by(|a, b| rank_cmp(a, b, equal_weights));
    ranked.into_iter().map(|r| r.node).collect()
}

/// What to do next in the selected region.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NextNode {
    /// Connect to this node.
    Try(RegionNode),
    /// Every candidate failed this round: back off, then `new_round`.
    RoundDone,
    /// The only candidates left are drained; the earliest of them may be
    /// tried again at this instant.
    WaitUntil(Instant),
}

/// Picks the node of the selected region to connect to, one round at a
/// time: each round walks the order from the top, skipping nodes that
/// already failed this round and nodes that recently sent `drain`. One per
/// selected region; a new region gets a new chooser.
#[derive(Debug, Clone)]
pub struct NodeChooser {
    order: Vec<RegionNode>,
    /// Failed this round.
    failed: HashSet<String>,
    /// Drained, skipped while another node is available.
    drained: HashMap<String, DrainMark>,
    /// The random part of the wait for a drained node left alone.
    drain_jitter: fn() -> Duration,
}

#[derive(Debug, Clone, Copy)]
struct DrainMark {
    /// The last `drain`.
    at: Instant,
    /// Skipped until then while another node is available.
    until: Instant,
    /// With no other node, tried again this long after `at`.
    alone_retry: Duration,
}

/// Uniform in `0..=DRAIN_ALONE_JITTER`.
fn random_drain_jitter() -> Duration {
    let max = u64::try_from(DRAIN_ALONE_JITTER.as_millis()).unwrap_or(u64::MAX);
    Duration::from_millis(rand::thread_rng().gen_range(0..=max))
}

impl NodeChooser {
    pub fn new(host_id: &str, nodes: &[RegionNode]) -> Self {
        NodeChooser {
            order: node_order(host_id, nodes).into_iter().cloned().collect(),
            failed: HashSet::new(),
            drained: HashMap::new(),
            drain_jitter: random_drain_jitter,
        }
    }

    /// The random part of [`DRAIN_ALONE_RETRY`] from `jitter` instead.
    #[cfg(test)]
    fn with_drain_jitter(mut self, jitter: fn() -> Duration) -> Self {
        self.drain_jitter = jitter;
        self
    }

    /// Config changed: recompute the order; keeps drain marks; forgets
    /// failures of nodes that are gone.
    pub fn set_nodes(&mut self, host_id: &str, nodes: &[RegionNode]) {
        self.order = node_order(host_id, nodes).into_iter().cloned().collect();
        let order = &self.order;
        self.failed
            .retain(|id| order.iter().any(|node| &node.id == id));
    }

    /// Next node of the current round: first not failed this round and not
    /// drained (drain marks expire). `RoundDone` when every candidate
    /// failed. When the only remaining candidates are drained, the one
    /// whose wait ([`DRAIN_ALONE_RETRY`] plus its jitter) since its `drain`
    /// ends first, once it has; `WaitUntil(t)` before that.
    pub fn next(&mut self, now: Instant) -> NextNode {
        self.drained.retain(|_, mark| mark.until > now);
        let mut retry: Option<(Instant, &RegionNode)> = None;
        for node in &self.order {
            if self.failed.contains(&node.id) {
                continue;
            }
            match self.drained.get(&node.id) {
                None => return NextNode::Try(node.clone()),
                Some(mark) => {
                    let at = mark.at + mark.alone_retry;
                    if retry.is_none_or(|(earliest, _)| at < earliest) {
                        retry = Some((at, node));
                    }
                }
            }
        }
        match retry {
            Some((at, node)) if at <= now => NextNode::Try(node.clone()),
            Some((at, _)) => NextNode::WaitUntil(at),
            None => NextNode::RoundDone,
        }
    }

    pub fn failed(&mut self, node_id: &str) {
        if self.contains(node_id) {
            self.failed.insert(node_id.to_string());
        }
    }

    /// Skip until `now + max(grace, DRAIN_SKIP_MIN)` while another node is
    /// available. A second drain never shortens an earlier, longer mark,
    /// and restarts the [`DRAIN_ALONE_RETRY`] wait with a new jitter.
    pub fn drained(&mut self, node_id: &str, grace: Duration, now: Instant) {
        let skip = grace.max(DRAIN_SKIP_MIN);
        // The grace comes from the node; never let it overflow the clock.
        let until = now
            .checked_add(skip)
            .unwrap_or_else(|| now + DRAIN_SKIP_MIN);
        let alone_retry = DRAIN_ALONE_RETRY + (self.drain_jitter)();
        self.drained
            .entry(node_id.to_string())
            .and_modify(|mark| {
                mark.at = now;
                mark.until = mark.until.max(until);
                mark.alone_retry = alone_retry;
            })
            .or_insert(DrainMark {
                at: now,
                until,
                alone_retry,
            });
    }

    /// Starts a new round (clears failures, not drain marks).
    pub fn new_round(&mut self) {
        self.failed.clear();
    }

    pub fn contains(&self, node_id: &str) -> bool {
        self.order.iter().any(|node| node.id == node_id)
    }
}

fn push_node(list: &mut Vec<LinkRelay>, seen: &mut HashSet<String>, node: &RegionNode) {
    let id = format!("{SRN_RELAY_ID_PREFIX}{}", node.id);
    if seen.insert(id.clone()) {
        list.push(LinkRelay {
            id,
            url: node.url.clone(),
        });
    }
}

/// SpaceRing part of the Device relay list: the current node first (or the
/// first in order when there is none), the selected region's order up to 3
/// in total, then the top 2 of every other non-retired region in config
/// order. Ids are `srn-<nodeId>`, urls the node urls. Deduplicated. Empty
/// when the selected region is not in the config.
pub fn srn_device_relays(
    host_id: &str,
    config: &RegionsConfig,
    selected: &str,
    current_node: Option<&str>,
) -> Vec<LinkRelay> {
    let Some(region) = config.region(selected) else {
        return Vec::new();
    };
    let mut list = Vec::new();
    let mut seen = HashSet::new();

    // A current node the config no longer lists has no url to hand out; the
    // order alone then leads.
    let current = current_node.and_then(|id| region.nodes.iter().find(|node| node.id == id));
    for node in current
        .into_iter()
        .chain(node_order(host_id, &region.nodes))
    {
        if list.len() >= SELECTED_REGION_RELAYS {
            break;
        }
        push_node(&mut list, &mut seen, node);
    }

    // The top of every other region lets an offline Device follow this Host
    // after it switched regions.
    for other in config
        .regions
        .iter()
        .filter(|other| other.id != region.id && !other.retired)
    {
        for node in node_order(host_id, &other.nodes)
            .into_iter()
            .take(OTHER_REGION_RELAYS)
        {
            push_node(&mut list, &mut seen, node);
        }
    }
    list
}

/// Merges the SpaceRing and own relays in slot order (`srn_first` as the
/// slot order puts them) and cuts to `DEVICE_RELAYS_MAX`, dropping
/// SpaceRing entries from the end first — the other regions, which come
/// last in `srn` — and never the selected region's entries ahead of the
/// own relays.
pub fn cap_device_relays(
    mut srn: Vec<LinkRelay>,
    own: Vec<LinkRelay>,
    srn_first: bool,
) -> Vec<LinkRelay> {
    let srn_room = DEVICE_RELAYS_MAX
        .saturating_sub(own.len())
        .max(srn.len().min(SELECTED_REGION_RELAYS));
    srn.truncate(srn_room);
    let mut merged = if srn_first {
        srn.extend(own);
        srn
    } else {
        let mut merged = own;
        merged.extend(srn);
        merged
    };
    merged.truncate(DEVICE_RELAYS_MAX);
    merged
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use codeg_relay_proto::Region;

    use super::*;

    fn node(id: &str, weight: u32) -> RegionNode {
        RegionNode {
            id: id.to_string(),
            url: format!("https://{id}.relay.codeg.app"),
            weight,
        }
    }

    fn nodes(prefix: &str, weights: &[u32]) -> Vec<RegionNode> {
        weights
            .iter()
            .enumerate()
            .map(|(i, weight)| node(&format!("{prefix}{i}"), *weight))
            .collect()
    }

    fn region(id: &str, nodes: Vec<RegionNode>, retired: bool) -> Region {
        Region {
            id: id.to_string(),
            name: id.to_uppercase(),
            names: BTreeMap::new(),
            api: format!("https://{id}.spacering.net"),
            shell_domain: format!("{id}.relay.codeg.app"),
            nodes,
            retired,
        }
    }

    fn config(regions: Vec<Region>) -> RegionsConfig {
        RegionsConfig {
            v: 1,
            rev: 1,
            regions,
        }
    }

    /// Deterministic pseudo-random host ids (splitmix64).
    fn host_ids(count: usize) -> Vec<String> {
        let mut state: u64 = 0x1234_5678_9abc_def0;
        (0..count)
            .map(|_| {
                state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
                let mut z = state;
                z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
                z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
                z ^= z >> 31;
                format!("{z:016x}{:08x}", z.rotate_left(17) as u32)
            })
            .collect()
    }

    fn ids(order: &[&RegionNode]) -> Vec<String> {
        order.iter().map(|node| node.id.clone()).collect()
    }

    fn relay_ids(list: &[LinkRelay]) -> Vec<String> {
        list.iter().map(|relay| relay.id.clone()).collect()
    }

    fn srn_id(node: &RegionNode) -> String {
        format!("srn-{}", node.id)
    }

    // ─── Order ──────────────────────────────────────────────────────────

    #[test]
    fn hash_is_sha256_prefix_big_endian() {
        // SHA-256("codeg-relay/hrw\nhost-a\nn1") starts with 654af8f00170c0dc.
        assert_eq!(hrw_x("host-a", "n1"), 0x654a_f8f0_0170_c0dc);
        assert_eq!(hrw_x("host-a", "n2"), 0x7217_d7a8_1a52_20de);
        assert_eq!(hrw_x("host-a", "n3"), 0xc748_ae22_3a1d_6d57);
    }

    #[test]
    fn fixed_vectors() {
        // Equal weights: highest x first.
        let equal = vec![node("n1", 1), node("n2", 1), node("n3", 1)];
        assert_eq!(ids(&node_order("host-a", &equal)), ["n3", "n2", "n1"]);

        // u ≈ 0.396 / 0.446 / 0.778 → -ln(u) ≈ 0.927 / 0.808 / 0.251.
        let heavy_n1 = vec![node("n1", 10), node("n2", 1), node("n3", 1)];
        assert_eq!(ids(&node_order("host-a", &heavy_n1)), ["n1", "n3", "n2"]);
        let heavy_n2 = vec![node("n1", 1), node("n2", 4), node("n3", 1)];
        assert_eq!(ids(&node_order("host-a", &heavy_n2)), ["n2", "n3", "n1"]);
    }

    #[test]
    fn order_is_deterministic_and_ignores_input_order() {
        let list = nodes("node-", &[1, 2, 1, 3, 1]);
        let mut reversed = list.clone();
        reversed.reverse();
        for host in host_ids(200) {
            let first = ids(&node_order(&host, &list));
            assert_eq!(first, ids(&node_order(&host, &list)));
            assert_eq!(first, ids(&node_order(&host, &reversed)));
            assert_eq!(first.len(), list.len());
        }
    }

    #[test]
    fn order_differs_between_hosts() {
        let list = nodes("node-", &[1, 1, 1, 1]);
        let firsts: HashSet<String> = host_ids(100)
            .iter()
            .map(|host| node_order(host, &list)[0].id.clone())
            .collect();
        assert_eq!(firsts.len(), list.len());
    }

    fn assert_shares(weights: &[u32]) {
        let list = nodes("node-", weights);
        let total: u32 = weights.iter().sum();
        let hosts = host_ids(10_000);
        let mut firsts = vec![0usize; list.len()];
        for host in &hosts {
            let first = node_order(host, &list)[0];
            let index = list.iter().position(|n| n.id == first.id).unwrap();
            firsts[index] += 1;
        }
        for (index, weight) in weights.iter().enumerate() {
            let expected = f64::from(*weight) * 100.0 / f64::from(total);
            let actual = firsts[index] as f64 * 100.0 / hosts.len() as f64;
            assert!(
                (actual - expected).abs() <= 3.0,
                "weights {weights:?}: node {index} first for {actual}% of hosts, expected {expected}%"
            );
        }
    }

    #[test]
    fn first_place_share_follows_weight() {
        assert_shares(&[1, 1, 1]);
        assert_shares(&[1, 2, 1]);
        assert_shares(&[3, 1]);
        assert_shares(&[1, 1, 2, 4]);
    }

    fn assert_removal_stable(weights: &[u32], removed: usize) {
        let full = nodes("node-", weights);
        let gone = full[removed].id.clone();
        let mut rest = full.clone();
        rest.remove(removed);
        let mut moved = 0;
        for host in host_ids(2_000) {
            let before = ids(&node_order(&host, &full));
            let after = ids(&node_order(&host, &rest));
            if before[0] == gone {
                moved += 1;
            } else {
                assert_eq!(before[0], after[0], "host {host} moved off a live node");
            }
            // The remaining nodes keep their relative order.
            let filtered: Vec<String> = before.into_iter().filter(|id| *id != gone).collect();
            assert_eq!(filtered, after);
        }
        assert!(moved > 0);
    }

    #[test]
    fn removing_a_node_moves_only_its_hosts() {
        assert_removal_stable(&[1, 1, 1, 1], 1);
        assert_removal_stable(&[1, 2, 1, 3], 1);
        assert_removal_stable(&[1, 2, 1, 3], 3);
    }

    #[test]
    fn equal_weights_compare_hashes_not_floats() {
        let a = node("a", 1);
        let b = node("b", 1);
        // Scores that disagree with x: the integer path must ignore them.
        let high = Ranked {
            node: &b,
            x: 10,
            score: 1.0,
        };
        let low = Ranked {
            node: &a,
            x: 5,
            score: 2.0,
        };
        assert_eq!(rank_cmp(&high, &low, true), Ordering::Less);
        assert_eq!(rank_cmp(&high, &low, false), Ordering::Greater);

        // Whatever the common weight, the order is by x.
        for host in host_ids(50) {
            let ones = nodes("node-", &[1, 1, 1, 1]);
            let sevens = nodes("node-", &[7, 7, 7, 7]);
            let mut by_x: Vec<&RegionNode> = ones.iter().collect();
            by_x.sort_by_key(|n| std::cmp::Reverse(hrw_x(&host, &n.id)));
            assert_eq!(ids(&node_order(&host, &ones)), ids(&by_x));
            assert_eq!(ids(&node_order(&host, &sevens)), ids(&by_x));
        }
    }

    #[test]
    fn ties_break_by_id() {
        let a = node("a", 1);
        let b = node("b", 2);
        let ra = Ranked {
            node: &a,
            x: 7,
            score: 3.0,
        };
        let rb = Ranked {
            node: &b,
            x: 7,
            score: 3.0,
        };
        assert_eq!(rank_cmp(&ra, &rb, true), Ordering::Less);
        assert_eq!(rank_cmp(&rb, &ra, true), Ordering::Greater);
        assert_eq!(rank_cmp(&ra, &rb, false), Ordering::Less);
        assert_eq!(rank_cmp(&rb, &ra, false), Ordering::Greater);
    }

    #[test]
    fn score_stays_finite_at_the_edges() {
        let top = hrw_score(u64::MAX, 1);
        assert!(top.is_finite() && top > 0.0);
        assert!(top > hrw_score(u64::MAX / 2, 1));
        let bottom = hrw_score(0, 1);
        assert!(bottom.is_finite() && bottom > 0.0);
        assert!(bottom < hrw_score(1 << 63, 1));
        assert!(hrw_score(u64::MAX / 3, 0).abs() < f64::EPSILON);
    }

    #[test]
    fn empty_and_single_node_orders() {
        assert!(node_order("host-a", &[]).is_empty());
        let one = vec![node("only", 5)];
        assert_eq!(ids(&node_order("host-a", &one)), ["only"]);
    }

    // ─── Chooser ────────────────────────────────────────────────────────

    const HOST: &str = "host-chooser";

    fn ordered(list: &[RegionNode]) -> Vec<RegionNode> {
        node_order(HOST, list).into_iter().cloned().collect()
    }

    /// A chooser whose drained nodes left alone wait exactly
    /// [`DRAIN_ALONE_RETRY`].
    fn chooser_of(list: &[RegionNode]) -> NodeChooser {
        NodeChooser::new(HOST, list).with_drain_jitter(|| Duration::ZERO)
    }

    #[test]
    fn a_node_left_alone_after_a_drain_waits_a_random_while() {
        let list = vec![node("only", 1)];
        let mut waits = HashSet::new();
        for _ in 0..40 {
            let mut chooser = NodeChooser::new(HOST, &list);
            let t0 = Instant::now();
            chooser.drained("only", Duration::ZERO, t0);
            let NextNode::WaitUntil(at) = chooser.next(t0) else {
                panic!("expected a wait");
            };
            let wait = at - t0;
            assert!(wait >= DRAIN_ALONE_RETRY, "{wait:?}");
            assert!(wait <= DRAIN_ALONE_RETRY + DRAIN_ALONE_JITTER, "{wait:?}");
            waits.insert(wait);
        }
        // Hosts drained together do not all come back together.
        assert!(waits.len() > 1, "{waits:?}");
    }

    #[test]
    fn a_node_gets_longer_than_one_login_attempt() {
        assert!(NODE_READY_TIMEOUT > LOGIN_ATTEMPT_TIMEOUT);
        assert!(REGION_SWITCH_TIMEOUT > NODE_READY_TIMEOUT);
    }

    #[test]
    fn rounds_walk_the_order_then_start_over() {
        let list = nodes("n", &[1, 1, 1]);
        let order = ordered(&list);
        let mut chooser = chooser_of(&list);
        let now = Instant::now();

        assert_eq!(chooser.next(now), NextNode::Try(order[0].clone()));
        // Not failed yet: the same node again.
        assert_eq!(chooser.next(now), NextNode::Try(order[0].clone()));
        chooser.failed(&order[0].id);
        assert_eq!(chooser.next(now), NextNode::Try(order[1].clone()));
        chooser.failed(&order[1].id);
        assert_eq!(chooser.next(now), NextNode::Try(order[2].clone()));
        chooser.failed(&order[2].id);
        assert_eq!(chooser.next(now), NextNode::RoundDone);

        chooser.new_round();
        assert_eq!(chooser.next(now), NextNode::Try(order[0].clone()));
    }

    #[test]
    fn unknown_failures_are_ignored() {
        let list = nodes("n", &[1, 1]);
        let mut chooser = chooser_of(&list);
        chooser.failed("elsewhere");
        assert!(!chooser.contains("elsewhere"));
        assert!(chooser.failed.is_empty());
    }

    #[test]
    fn drained_node_is_skipped_until_the_mark_expires() {
        let list = nodes("n", &[1, 1, 1]);
        let order = ordered(&list);
        let mut chooser = chooser_of(&list);
        let t0 = Instant::now();

        // A short grace still skips for DRAIN_SKIP_MIN.
        chooser.drained(&order[0].id, Duration::from_secs(30), t0);
        assert_eq!(chooser.next(t0), NextNode::Try(order[1].clone()));
        let just_before = t0 + DRAIN_SKIP_MIN - Duration::from_millis(1);
        assert_eq!(chooser.next(just_before), NextNode::Try(order[1].clone()));
        assert_eq!(
            chooser.next(t0 + DRAIN_SKIP_MIN),
            NextNode::Try(order[0].clone())
        );

        // A longer grace wins over the minimum.
        let t1 = t0 + Duration::from_secs(1_000);
        let grace = Duration::from_secs(300);
        chooser.drained(&order[0].id, grace, t1);
        assert_eq!(
            chooser.next(t1 + Duration::from_secs(200)),
            NextNode::Try(order[1].clone())
        );
        assert_eq!(chooser.next(t1 + grace), NextNode::Try(order[0].clone()));
    }

    #[test]
    fn a_later_drain_does_not_shorten_an_earlier_one() {
        let list = nodes("n", &[1, 1]);
        let order = ordered(&list);
        let mut chooser = chooser_of(&list);
        let t0 = Instant::now();
        chooser.drained(&order[0].id, Duration::from_secs(600), t0);
        chooser.drained(&order[0].id, Duration::ZERO, t0);
        assert_eq!(
            chooser.next(t0 + Duration::from_secs(300)),
            NextNode::Try(order[1].clone())
        );
    }

    #[test]
    fn single_node_region_retries_a_drained_node_after_a_few_seconds() {
        let list = vec![node("only", 1)];
        let mut chooser = chooser_of(&list);
        let t0 = Instant::now();
        assert_eq!(chooser.next(t0), NextNode::Try(list[0].clone()));

        chooser.drained("only", Duration::from_secs(30), t0);
        let retry = t0 + DRAIN_ALONE_RETRY;
        assert_eq!(chooser.next(t0), NextNode::WaitUntil(retry));
        assert_eq!(chooser.next(retry), NextNode::Try(list[0].clone()));

        // Still draining: it refuses with another `drain`, and the wait
        // starts over from there.
        chooser.drained("only", Duration::ZERO, retry);
        assert_eq!(
            chooser.next(retry),
            NextNode::WaitUntil(retry + DRAIN_ALONE_RETRY)
        );

        // Restarting: it fails like any node, the round ends, and the next
        // round tries it again.
        let later = retry + DRAIN_ALONE_RETRY;
        assert_eq!(chooser.next(later), NextNode::Try(list[0].clone()));
        chooser.failed("only");
        assert_eq!(chooser.next(later), NextNode::RoundDone);
        chooser.new_round();
        assert_eq!(chooser.next(later), NextNode::Try(list[0].clone()));
    }

    #[test]
    fn waits_for_the_earliest_drain_when_the_rest_failed() {
        let list = nodes("n", &[1, 1, 1]);
        let order = ordered(&list);
        let mut chooser = chooser_of(&list);
        let t0 = Instant::now();
        chooser.drained(&order[0].id, Duration::from_secs(600), t0);
        chooser.drained(&order[1].id, Duration::from_secs(10), t0);
        chooser.failed(&order[2].id);
        assert_eq!(
            chooser.next(t0),
            NextNode::WaitUntil(t0 + DRAIN_ALONE_RETRY)
        );
        // The one drained first goes first.
        let t1 = t0 + Duration::from_secs(1);
        chooser.drained(&order[1].id, Duration::ZERO, t1);
        assert_eq!(
            chooser.next(t0 + DRAIN_ALONE_RETRY),
            NextNode::Try(order[0].clone())
        );

        // A drained node that also failed is out for the round.
        chooser.failed(&order[0].id);
        chooser.failed(&order[1].id);
        assert_eq!(chooser.next(t0), NextNode::RoundDone);

        // A new round keeps the drain marks.
        chooser.new_round();
        assert_eq!(chooser.next(t0), NextNode::Try(order[2].clone()));
        chooser.failed(&order[2].id);
        assert_eq!(
            chooser.next(t0),
            NextNode::WaitUntil(t0 + DRAIN_ALONE_RETRY)
        );
    }

    #[test]
    fn empty_region_ends_the_round() {
        let mut chooser = chooser_of(&[]);
        assert_eq!(chooser.next(Instant::now()), NextNode::RoundDone);
    }

    #[test]
    fn removed_nodes_are_gone_and_their_failures_forgotten() {
        let list = nodes("n", &[1, 1, 1]);
        let order = ordered(&list);
        let mut chooser = chooser_of(&list);
        let now = Instant::now();

        let gone = order[1].clone();
        chooser.failed(&gone.id);
        let rest: Vec<RegionNode> = list.iter().filter(|n| n.id != gone.id).cloned().collect();
        chooser.set_nodes(HOST, &rest);
        assert!(!chooser.contains(&gone.id));
        for node in &rest {
            assert!(chooser.contains(&node.id));
        }
        // Never offered while it is not in the config.
        chooser.failed(&order[0].id);
        assert_eq!(chooser.next(now), NextNode::Try(order[2].clone()));
        chooser.failed(&order[2].id);
        assert_eq!(chooser.next(now), NextNode::RoundDone);

        // Back in the config: its old failure no longer counts, the
        // failures of the nodes that stayed still do.
        chooser.set_nodes(HOST, &list);
        assert_eq!(chooser.next(now), NextNode::Try(gone));
    }

    #[test]
    fn set_nodes_keeps_drain_marks() {
        let list = nodes("n", &[1, 1]);
        let order = ordered(&list);
        let mut chooser = chooser_of(&list);
        let t0 = Instant::now();
        chooser.drained(&order[0].id, Duration::from_secs(30), t0);

        // A new node joins: the drained node stays skipped.
        let mut grown = list.clone();
        grown.push(node("n9", 1));
        chooser.set_nodes(HOST, &grown);
        for candidate in &grown {
            if candidate.id != order[0].id {
                chooser.failed(&candidate.id);
            }
        }
        assert_eq!(
            chooser.next(t0),
            NextNode::WaitUntil(t0 + DRAIN_ALONE_RETRY)
        );

        // Dropped and re-added within the window: still skipped.
        chooser.new_round();
        let without: Vec<RegionNode> = grown
            .iter()
            .filter(|n| n.id != order[0].id)
            .cloned()
            .collect();
        chooser.set_nodes(HOST, &without);
        chooser.set_nodes(HOST, &grown);
        for candidate in &grown {
            if candidate.id != order[0].id {
                chooser.failed(&candidate.id);
            }
        }
        assert_eq!(
            chooser.next(t0),
            NextNode::WaitUntil(t0 + DRAIN_ALONE_RETRY)
        );
        assert_eq!(
            chooser.next(t0 + DRAIN_SKIP_MIN),
            NextNode::Try(order[0].clone())
        );
    }

    #[test]
    fn set_nodes_follows_the_new_order() {
        let list = nodes("n", &[1, 1, 1]);
        let mut chooser = chooser_of(&list);
        let reweighted = nodes("n", &[1, 5, 2]);
        chooser.set_nodes(HOST, &reweighted);
        let expected = node_order(HOST, &reweighted)[0].clone();
        assert_eq!(chooser.next(Instant::now()), NextNode::Try(expected));
    }

    // ─── Device relay list ──────────────────────────────────────────────

    const DEVICE_HOST: &str = "host-devices";

    fn sample_config() -> RegionsConfig {
        config(vec![
            region("cn", nodes("cn", &[1, 1, 1, 1, 1]), false),
            region("us", nodes("us", &[1, 2, 1]), false),
            region("eu", nodes("eu", &[1, 1, 1]), true),
            region("sg", nodes("sg", &[1]), false),
        ])
    }

    fn top(config: &RegionsConfig, region_id: &str, count: usize) -> Vec<String> {
        let region = config.region(region_id).unwrap();
        node_order(DEVICE_HOST, &region.nodes)
            .into_iter()
            .take(count)
            .map(srn_id)
            .collect()
    }

    #[test]
    fn device_list_without_a_current_node_follows_the_order() {
        let config = sample_config();
        let list = srn_device_relays(DEVICE_HOST, &config, "cn", None);
        let mut expected = top(&config, "cn", 3);
        expected.extend(top(&config, "us", 2));
        expected.extend(top(&config, "sg", 2));
        assert_eq!(relay_ids(&list), expected);
        assert_eq!(list.len(), 3 + 2 + 1);

        // Urls are the node urls; nothing from the retired region.
        let all: Vec<&RegionNode> = config.regions.iter().flat_map(|r| &r.nodes).collect();
        for relay in &list {
            let node = all.iter().find(|n| srn_id(n) == relay.id).unwrap();
            assert_eq!(relay.url, node.url);
            assert!(!relay.id.starts_with("srn-eu"));
        }
    }

    #[test]
    fn device_list_puts_the_current_node_first() {
        let config = sample_config();
        let cn = config.region("cn").unwrap();
        let order = node_order(DEVICE_HOST, &cn.nodes);

        // Current node outside the top 3: it leads, then the top 2.
        let list = srn_device_relays(DEVICE_HOST, &config, "cn", Some(order[3].id.as_str()));
        let ids = relay_ids(&list);
        assert_eq!(
            ids[..3],
            [srn_id(order[3]), srn_id(order[0]), srn_id(order[1])]
        );

        // Current node inside the top 3: no duplicate, still 3 in total.
        let list = srn_device_relays(DEVICE_HOST, &config, "cn", Some(order[1].id.as_str()));
        let ids = relay_ids(&list);
        assert_eq!(
            ids[..3],
            [srn_id(order[1]), srn_id(order[0]), srn_id(order[2])]
        );
        let unique: HashSet<&String> = ids.iter().collect();
        assert_eq!(unique.len(), ids.len());

        // A current node the config does not list: as if there were none.
        let list = srn_device_relays(DEVICE_HOST, &config, "cn", Some("vanished"));
        assert_eq!(
            relay_ids(&list),
            relay_ids(&srn_device_relays(DEVICE_HOST, &config, "cn", None))
        );
    }

    #[test]
    fn device_list_with_a_small_or_retired_selected_region() {
        let config = config(vec![
            region("cn", nodes("cn", &[1, 1]), false),
            region("us", nodes("us", &[1, 1, 1]), true),
            region("eu", nodes("eu", &[1, 1, 1]), false),
        ]);
        // Fewer than 3 nodes: all of them, then the other regions.
        let list = srn_device_relays(DEVICE_HOST, &config, "cn", None);
        let mut expected = top(&config, "cn", 3);
        expected.extend(top(&config, "eu", 2));
        assert_eq!(relay_ids(&list), expected);

        // A retired selected region still works as usual; the other retired
        // regions stay out.
        let list = srn_device_relays(DEVICE_HOST, &config, "us", None);
        let mut expected = top(&config, "us", 3);
        expected.extend(top(&config, "cn", 2));
        expected.extend(top(&config, "eu", 2));
        assert_eq!(relay_ids(&list), expected);
    }

    #[test]
    fn device_list_is_empty_for_a_missing_region() {
        let config = sample_config();
        assert!(srn_device_relays(DEVICE_HOST, &config, "mars", None).is_empty());
    }

    fn own_relays(count: usize) -> Vec<LinkRelay> {
        (0..count)
            .map(|i| LinkRelay {
                id: format!("own-{i}"),
                url: format!("https://relay{i}.example.com"),
            })
            .collect()
    }

    fn big_config() -> RegionsConfig {
        let mut regions = vec![region("r00", nodes("r00-", &[1, 1, 1, 1, 1]), false)];
        for i in 1..16 {
            let id = format!("r{i:02}");
            regions.push(region(&id, nodes(&format!("{id}-"), &[1, 1, 1]), i == 7));
        }
        config(regions)
    }

    #[test]
    fn cap_cuts_other_regions_from_the_end_first() {
        let config = big_config();
        let srn = srn_device_relays(DEVICE_HOST, &config, "r00", None);
        // 3 selected + 2 × 14 non-retired others.
        assert_eq!(srn.len(), 3 + 2 * 14);
        let own = own_relays(5);

        let capped = cap_device_relays(srn.clone(), own.clone(), true);
        assert_eq!(capped.len(), DEVICE_RELAYS_MAX);
        let keep = DEVICE_RELAYS_MAX - own.len();
        assert_eq!(capped[..keep], srn[..keep]);
        assert_eq!(capped[keep..], own[..]);
        // The selected region's entries all survive.
        assert_eq!(relay_ids(&capped[..3]), top(&config, "r00", 3));

        let capped = cap_device_relays(srn.clone(), own.clone(), false);
        assert_eq!(capped.len(), DEVICE_RELAYS_MAX);
        assert_eq!(capped[..own.len()], own[..]);
        assert_eq!(capped[own.len()..], srn[..keep]);

        let capped = cap_device_relays(srn.clone(), Vec::new(), true);
        assert_eq!(capped[..], srn[..DEVICE_RELAYS_MAX]);
    }

    #[test]
    fn cap_keeps_a_short_list_whole() {
        let config = sample_config();
        let srn = srn_device_relays(DEVICE_HOST, &config, "cn", Some("cn2"));
        let own = own_relays(2);
        let capped = cap_device_relays(srn.clone(), own.clone(), true);
        let mut expected = srn.clone();
        expected.extend(own.clone());
        assert_eq!(capped, expected);
        assert_eq!(capped[0].id, "srn-cn2");

        assert_eq!(cap_device_relays(Vec::new(), own.clone(), true), own);
        assert_eq!(cap_device_relays(srn.clone(), Vec::new(), false), srn);
    }

    #[test]
    fn cap_never_drops_the_selected_region_for_own_relays() {
        let config = big_config();
        let srn = srn_device_relays(DEVICE_HOST, &config, "r00", None);
        let own = own_relays(DEVICE_RELAYS_MAX);
        let capped = cap_device_relays(srn.clone(), own.clone(), true);
        assert_eq!(capped.len(), DEVICE_RELAYS_MAX);
        assert_eq!(capped[..3], srn[..3]);
        assert_eq!(capped[3..], own[..DEVICE_RELAYS_MAX - 3]);
    }
}
