//! Managed order books at any depth, through public paths against real local sockets.
//!
//! The server here behaves like the public stream contract: it publishes only on
//! the tiers 1, 20, 50, 200 and 500, each as a SET diff of that tier's own top-N
//! view, and refuses a subscribe at any other depth with Centrifugo error 107. Snapshots answer at every depth tier,
//! no tier meaning 50, and name the tier they served.

use super::centrifugo::{Centrifugo, centrifugo_publication};
use super::hardening_support::{HttpScript, MockHttpServer, connect_proto_ok};
use buffa::Message as _;
use polyester::codecs::decode::{DEPTH_TIERS, depth_tier_for_levels, depth_tier_levels};
use polyester::models::{OrderbookData, OrderbookLevel};
use polyester::orderbook::Subscription;
use polyester::proto::orderbook::v1::{
    GetOrderBookRequest, GetOrderBookResponse, OrderBookDelta, PriceLevel,
};
use polyester::proto::polyester::r#type::v1::DepthTier;
use polyester::services::CreateSubscriptionOptions;
use polyester::{Client, Config, Error};
use serde_json::json;
use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const TIERS: [u32; 5] = [1, 20, 50, 200, 500];
const UNIT: i64 = 1_000_000_000; // One quote unit, in price ticks.
const BEST_BID: i64 = 2000 * UNIT;
const BEST_ASK: i64 = 2001 * UNIT;
const WAIT: Duration = Duration::from_secs(5);

fn channel_for(depth: u32) -> String {
    format!("public:spot:orderbook:deltas:depth:{depth}:1:proto")
}

fn tier_for(depth: u32) -> u32 {
    *TIERS.iter().find(|tier| **tier >= depth).unwrap()
}

type Side = BTreeMap<i64, i64>;

fn top_bids(side: &Side, depth: u32) -> Side {
    side.iter()
        .rev()
        .take(depth as usize)
        .map(|(price, qty)| (*price, *qty))
        .collect()
}

fn top_asks(side: &Side, depth: u32) -> Side {
    side.iter()
        .take(depth as usize)
        .map(|(price, qty)| (*price, *qty))
        .collect()
}

fn proto_levels(side: &Side, descending: bool) -> Vec<PriceLevel> {
    let level = |(price, qty): (&i64, &i64)| PriceLevel {
        price_ticks: *price,
        qty_scaled: *qty,
        ..Default::default()
    };
    if descending {
        side.iter().rev().map(level).collect()
    } else {
        side.iter().map(level).collect()
    }
}

fn level_diff(old: &Side, new: &Side) -> Side {
    let mut changes: Side = new
        .iter()
        .filter(|(price, qty)| old.get(price) != Some(qty))
        .map(|(price, qty)| (*price, *qty))
        .collect();
    for price in old.keys() {
        if !new.contains_key(price) {
            changes.insert(*price, 0);
        }
    }
    changes
}

#[derive(Clone)]
struct Published {
    bids: Side,
    asks: Side,
    seq: u64,
}

struct Book {
    bids: Side,
    asks: Side,
    seq: u64,
    available: bool,
    snapshots: Vec<u32>,
    wire_depths: Vec<u32>,
    epoch: u64,
    published: HashMap<u32, Published>,
    /// When set, every snapshot names this tier instead of the one served.
    served_tier: Option<buffa::EnumValue<DepthTier>>,
    /// When set, the next snapshot is answered after this delay.
    snapshot_delay: Option<Duration>,
}

impl Book {
    fn new(levels: i64) -> Self {
        let bids: Side = (0..levels).map(|i| (BEST_BID - i * UNIT, 5)).collect();
        let asks: Side = (0..levels).map(|i| (BEST_ASK + i * UNIT, 5)).collect();
        let published = TIERS
            .iter()
            .map(|tier| {
                let view = Published {
                    bids: top_bids(&bids, *tier),
                    asks: top_asks(&asks, *tier),
                    seq: 100,
                };
                (*tier, view)
            })
            .collect();
        Self {
            bids,
            asks,
            seq: 100,
            available: true,
            snapshots: Vec::new(),
            wire_depths: Vec::new(),
            epoch: 3,
            published,
            served_tier: None,
            snapshot_delay: None,
        }
    }

    /// The snapshot at the request's tier, or 50 for none; `None` for a
    /// tier the server does not define. `wire_depths` records each request's
    /// levels, 0 for no tier.
    fn snapshot(&mut self, request: &GetOrderBookRequest) -> Option<GetOrderBookResponse> {
        let asked = depth_tier_levels(&request.depth);
        let unset = request.depth.to_i32() == 0;
        self.wire_depths.push(asked.unwrap_or(0));
        let depth = match asked {
            Some(levels) => levels,
            None if unset => 50,
            None => return None,
        };
        self.snapshots.push(depth);
        let (bids, asks) = if self.available {
            (
                proto_levels(&top_bids(&self.bids, depth), true),
                proto_levels(&top_asks(&self.asks, depth), false),
            )
        } else {
            (Vec::new(), Vec::new())
        };
        Some(GetOrderBookResponse {
            symbol_id: 1,
            book_seq: self.seq,
            book_epoch: if self.available { self.epoch } else { 0 },
            depth: self
                .served_tier
                .unwrap_or_else(|| depth_tier_for_levels(depth).expect("a tier").into()),
            available: self.available,
            bids,
            asks,
            ..Default::default()
        })
    }
}

/// A book published per tier as SET diffs, and read through the snapshot API.
struct Market {
    book: Arc<Mutex<Book>>,
    ws: Centrifugo,
    http: MockHttpServer,
    delivered: Mutex<HashMap<String, usize>>,
}

impl Market {
    async fn spawn(levels: i64) -> Self {
        let book = Arc::new(Mutex::new(Book::new(levels)));
        let answering = book.clone();
        let http = MockHttpServer::spawn(move |request| {
            if request.method == "POST" && request.path.ends_with("/GetOrderBook") {
                let message = GetOrderBookRequest::decode_from_slice(&request.body).unwrap();
                let (snapshot, delay) = {
                    let mut book = answering.lock().unwrap();
                    (book.snapshot(&message), book.snapshot_delay.take())
                };
                match snapshot {
                    Some(snapshot) => match (delay, connect_proto_ok(&snapshot)) {
                        (
                            Some(delay),
                            HttpScript::Raw {
                                status,
                                headers,
                                body,
                            },
                        ) => HttpScript::RawAfter {
                            delay,
                            status,
                            headers,
                            body,
                        },
                        (_, script) => script,
                    },
                    None => HttpScript::Json {
                        status: 400,
                        body: format!(
                            r#"{{"code":"invalid_argument","message":"depth {} is no tier"}}"#,
                            message.depth.to_i32()
                        )
                        .into_bytes(),
                    },
                }
            } else {
                HttpScript::NotFound
            }
        })
        .await;
        let ws = Centrifugo::spawn().await;
        ws.refuse_subscribes(|channel| {
            let depth: u32 = channel
                .strip_prefix("public:spot:orderbook:deltas:depth:")?
                .split(':')
                .next()?
                .parse()
                .ok()?;
            (!TIERS.contains(&depth)).then_some(107)
        });
        Self {
            book,
            ws,
            http,
            delivered: Mutex::default(),
        }
    }

    fn client(&self) -> Client {
        let client = Client::new(Config {
            api_url: Some(self.http.base_url()),
            ws_url: Some(self.ws.url.clone()),
            hydrate_catalogs: false,
            ..Default::default()
        })
        .unwrap();
        client
            .catalogs
            .hydrate_spot_config_json(json!({"pairs": [
                {"symbol": "BTC-USDT", "symbol_id": 1, "base_quantity_scale": 8}
            ]}))
            .unwrap();
        client
    }

    async fn await_subscribed(&self, depth: u32) {
        self.ws.await_subscribed(&channel_for(depth)).await;
    }

    fn delivered(&self, depth: u32) -> usize {
        *self
            .delivered
            .lock()
            .unwrap()
            .get(&channel_for(depth))
            .unwrap_or(&0)
    }

    fn snapshots(&self) -> Vec<u32> {
        self.book.lock().unwrap().snapshots.clone()
    }

    fn wire_depths(&self) -> Vec<u32> {
        self.book.lock().unwrap().wire_depths.clone()
    }

    fn connections(&self) -> usize {
        self.ws.connects.load(Ordering::SeqCst)
    }

    /// Delivers one delta to whatever subscribed at `depth`, as given.
    fn send(&self, depth: u32, start: u64, end: u64, bids: &Side, asks: &Side, reset: bool) {
        let channel = channel_for(depth);
        let delta = OrderBookDelta {
            symbol_id: 1,
            book_seq_start: start,
            book_seq_end: end,
            reset,
            bids: proto_levels(bids, true),
            asks: proto_levels(asks, false),
            ..Default::default()
        };
        if self
            .ws
            .try_push(&channel, centrifugo_publication(&delta.encode_to_vec()))
        {
            *self.delivered.lock().unwrap().entry(channel).or_insert(0) += 1;
        }
    }

    /// Advances the sequence and sends each tier's diff, on the tiers only.
    fn publish(&self, change: impl FnOnce(&mut Book)) {
        let mut book = self.book.lock().unwrap();
        change(&mut book);
        book.seq += 1;
        let seq = book.seq;
        for tier in TIERS {
            let bids = top_bids(&book.bids, tier);
            let asks = top_asks(&book.asks, tier);
            let last = book.published[&tier].clone();
            let bid_diff = level_diff(&last.bids, &bids);
            let ask_diff = level_diff(&last.asks, &asks);
            if bid_diff.is_empty() && ask_diff.is_empty() {
                continue;
            }
            self.send(tier, last.seq, seq, &bid_diff, &ask_diff, false);
            book.published.insert(tier, Published { bids, asks, seq });
        }
    }

    fn update(&self, change: impl FnOnce(&mut Book)) {
        change(&mut self.book.lock().unwrap());
    }

    /// Sends the tier's full view as a reset at the book's sequence, as the
    /// publisher does periodically and after a gap.
    fn reset(&self, tier: u32) {
        let mut book = self.book.lock().unwrap();
        let bids = top_bids(&book.bids, tier);
        let asks = top_asks(&book.asks, tier);
        let seq = book.seq;
        self.send(tier, 0, seq, &bids, &asks, true);
        book.published.insert(tier, Published { bids, asks, seq });
    }
}

async fn book(client: &Client, depth: Option<u32>, bucket: Option<&str>) -> Subscription {
    client
        .orderbook
        .create_subscription(CreateSubscriptionOptions {
            symbol: "BTC-USDT".into(),
            depth,
            bucket: bucket.map(str::to_owned),
            ..Default::default()
        })
        .await
        .unwrap()
}

async fn next_view(sub: &mut Subscription, what: &str) -> OrderbookData {
    match tokio::time::timeout(WAIT, sub.updates().recv()).await {
        Ok(Some(view)) => view,
        Ok(None) => panic!("no {what}: stream ended: {:?}", sub.err()),
        Err(_) => panic!("no {what} within {WAIT:?}: the managed book went silent"),
    }
}

fn ticks(levels: &[OrderbookLevel]) -> Vec<i64> {
    levels
        .iter()
        .map(|level| level.price.as_ref().unwrap().as_ticks())
        .collect()
}

fn qtys(levels: &[OrderbookLevel]) -> Vec<i64> {
    levels
        .iter()
        .map(|level| level.qty.as_ref().unwrap().as_scaled())
        .collect()
}

fn ladder(from: i64, step: i64, count: u32) -> Vec<i64> {
    (0..i64::from(count)).map(|i| from + i * step).collect()
}

// Without this, a server that publishes everywhere would make every test here
// pass: a raw subscribe at an unpublished depth is refused (107), and one at a
// published tier delivers.
#[tokio::test]
async fn control_an_unpublished_channel_is_refused() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let refused = client.realtime.subscribe_raw(&channel_for(10)).await;
    assert!(refused.is_err(), "the unpublished channel was accepted");
    let mut live = client
        .realtime
        .subscribe_raw(&channel_for(20))
        .await
        .unwrap();
    market.await_subscribed(20).await;

    market.publish(|book| {
        book.bids.insert(BEST_BID, 7);
    });

    let row = tokio::time::timeout(WAIT, live.recv()).await.unwrap();
    assert!(row.is_some(), "the published tier delivered nothing");
    assert_eq!(market.delivered(10), 0);
    assert_eq!(market.delivered(20), 1);
}

#[tokio::test]
async fn depth_measured_silent_now_updates_on_deltas() {
    for depth in [5u32, 10, 25, 100] {
        let market = Market::spawn(600).await;
        let client = market.client();
        let mut sub = book(&client, Some(depth), None).await;
        let first = next_view(&mut sub, "first view").await;
        market.ws.await_subscribes(1).await;

        market.publish(|book| {
            book.bids.insert(BEST_BID, 7);
        });
        let updated = next_view(&mut sub, "view after a market move").await;

        assert_eq!(
            market.delivered(tier_for(depth)),
            1,
            "no delta was delivered"
        );
        assert_eq!(qtys(&first.bids)[0], 5);
        assert_eq!(qtys(&updated.bids)[0], 7);
        assert_eq!(
            (first.book_seq.as_str(), updated.book_seq.as_str()),
            ("100", "101")
        );
        assert_eq!(updated.bids.len(), depth as usize);
        assert_eq!(updated.asks.len(), depth as usize);
    }
}

#[tokio::test]
async fn every_requested_depth_rides_its_tier_and_trims() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut seen = std::collections::BTreeSet::new();
    let mut qty = 5;
    for depth in 1..=500u32 {
        let tier = tier_for(depth);
        seen.insert(tier);
        let mut sub = book(&client, Some(depth), None).await;
        market.await_subscribed(tier).await;
        let first = next_view(&mut sub, "first view").await;
        assert_eq!(*market.snapshots().last().unwrap(), tier, "depth {depth}");
        assert_eq!(first.depth, depth);
        assert_eq!(ticks(&first.bids), ladder(BEST_BID, -UNIT, depth));
        assert_eq!(ticks(&first.asks), ladder(BEST_ASK, UNIT, depth));

        let before = market.delivered(tier);
        qty += 1;
        market.publish(|book| {
            book.bids.insert(BEST_BID, qty);
        });
        let updated = next_view(&mut sub, "view after a delta").await;
        assert_eq!(market.delivered(tier), before + 1, "depth {depth}");
        assert_eq!(updated.depth, depth);
        assert_eq!(qtys(&updated.bids)[0], qty, "depth {depth}");
        assert_eq!(updated.bids.len(), depth as usize);
        assert_eq!(updated.asks.len(), depth as usize);
        sub.close();
    }
    assert_eq!(seen.into_iter().collect::<Vec<_>>(), TIERS);
    assert_eq!(market.connections(), 500);
}

#[tokio::test]
async fn each_tier_uses_itself_for_channel_snapshot_and_view() {
    for tier in TIERS {
        let market = Market::spawn(600).await;
        let client = market.client();
        let mut sub = book(&client, Some(tier), None).await;
        market.await_subscribed(tier).await;
        let view = next_view(&mut sub, "first view").await;
        assert_eq!(market.snapshots(), [tier]);
        assert_eq!(market.wire_depths(), [tier], "the snapshot rides the tier");
        assert_eq!(view.depth, tier);
        assert_eq!(view.bids.len(), tier as usize);
        assert_eq!(view.asks.len(), tier as usize);
        // A managed view is not a snapshot: the stream carries no epoch.
        assert_eq!(view.book_epoch, "");
        market.publish(|book| {
            book.asks.insert(BEST_ASK, 9);
        });
        let updated = next_view(&mut sub, "view after a delta").await;
        assert_eq!(qtys(&updated.asks)[0], 9);
    }
}

#[tokio::test]
async fn default_depth_stays_fifty() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = book(&client, None, None).await;
    market.await_subscribed(50).await;
    assert_eq!(next_view(&mut sub, "first view").await.depth, 50);
}

#[tokio::test]
async fn unservable_depth_is_refused_before_connecting() {
    for depth in [501u32, 1000, 5000, 0] {
        let market = Market::spawn(600).await;
        let client = market.client();
        let refused = client
            .orderbook
            .create_subscription(CreateSubscriptionOptions {
                symbol: "BTC-USDT".into(),
                depth: Some(depth),
                ..Default::default()
            })
            .await
            .err()
            .unwrap_or_else(|| panic!("depth {depth} was accepted"));
        assert!(
            matches!(&refused, Error::Validation(_)) && refused.to_string().contains("depth"),
            "{refused:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(market.connections(), 0, "depth {depth} reached the server");
        assert!(market.snapshots().is_empty());

        // Control: the same client does reach this server at the top tier.
        let mut sub = book(&client, Some(500), None).await;
        next_view(&mut sub, "first view").await;
        assert_eq!(market.connections(), 1);
        assert_eq!(market.snapshots(), [500]);
    }
}

#[tokio::test]
async fn refusal_above_the_top_tier_names_the_limit_and_the_snapshot() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let refused = client
        .orderbook
        .create_subscription(CreateSubscriptionOptions {
            symbol: "BTC-USDT".into(),
            depth: Some(1000),
            ..Default::default()
        })
        .await
        .err()
        .expect("depth 1000 was accepted");
    let text = refused.to_string();
    assert!(
        text.contains("500") && text.contains("orderbook.get"),
        "{text}"
    );
}

// Fails if the snapshot is taken at the requested depth: level 11 would be unknown.
#[tokio::test]
async fn trimmed_view_promotes_the_next_level_after_a_removal() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = book(&client, Some(10), None).await;
    market.await_subscribed(20).await;
    let first = next_view(&mut sub, "first view").await;
    assert_eq!(*ticks(&first.bids).last().unwrap(), BEST_BID - 9 * UNIT);

    market.publish(|book| {
        book.bids.remove(&BEST_BID);
    });
    let updated = next_view(&mut sub, "view after a removal").await;

    assert_eq!(ticks(&updated.bids), ladder(BEST_BID - UNIT, -UNIT, 10));
}

#[tokio::test]
async fn levels_outside_the_view_stay_tracked() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = book(&client, Some(10), None).await;
    market.await_subscribed(20).await;
    next_view(&mut sub, "first view").await;
    let deep = BEST_BID - 14 * UNIT;

    market.publish(|book| {
        book.bids.insert(deep, 33);
    });
    let quiet = next_view(&mut sub, "view after a deep change").await;
    assert!(!ticks(&quiet.bids).contains(&deep), "trimmed to the depth");
    assert_eq!(quiet.book_seq, "101");

    market.publish(|book| {
        for i in 0..5 {
            book.bids.remove(&(BEST_BID - i * UNIT));
        }
    });
    let promoted = next_view(&mut sub, "view after removals").await;
    let index = ticks(&promoted.bids)
        .iter()
        .position(|price| *price == deep)
        .expect("the deep level moved into the view");
    assert_eq!(qtys(&promoted.bids)[index], 33);
}

/// A gap leaves the book out of sync until the next reset: the view says so,
/// later updates are ignored, and no snapshot is fetched, since one would not
/// line up with the stream either.
#[tokio::test]
async fn gap_in_a_delta_outside_the_view_waits_for_the_next_reset() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = book(&client, Some(10), None).await;
    market.await_subscribed(20).await;
    next_view(&mut sub, "first view").await;
    let deep = BEST_BID - 14 * UNIT;

    // Sequences from the snapshot's 100, skipping ahead; only level 15 changes.
    market.update(|book| {
        book.bids.insert(deep, 44);
        book.seq = 200;
    });
    market.send(20, 150, 200, &Side::from([(deep, 44)]), &Side::new(), false);
    let stale = next_view(&mut sub, "view after the gap").await;
    assert!(
        !stale.available,
        "a book that missed an update is not current"
    );
    assert_eq!(stale.book_seq, "100");

    // A later update continues the missed one, not this book: ignored.
    market.publish(|book| {
        book.bids.insert(BEST_BID, 9);
    });
    market.reset(20);
    let recovered = next_view(&mut sub, "view after the reset").await;
    assert!(recovered.available);
    assert_eq!(recovered.book_seq, "201");
    assert_eq!(qtys(&recovered.bids)[0], 9);
    assert_eq!(recovered.bids.len(), 10);
    assert_eq!(market.snapshots(), [20], "no snapshot is fetched on a gap");
}

#[tokio::test]
async fn sequence_zero_snapshot_still_detects_a_gap_at_a_trimmed_depth() {
    let market = Market::spawn(600).await;
    market.update(|book| book.seq = 0);
    let client = market.client();
    let mut sub = book(&client, Some(10), None).await;
    market.await_subscribed(20).await;
    let first = next_view(&mut sub, "first view").await;
    assert_eq!(first.book_seq, "0");
    assert_eq!(first.bids.len(), 10);

    market.update(|book| book.seq = 6);
    market.send(20, 5, 6, &Side::from([(BEST_BID, 8)]), &Side::new(), false);
    let stale = next_view(&mut sub, "view after the gap").await;

    assert_eq!(market.snapshots(), [20]);
    assert!(!stale.available);
    assert_eq!(stale.book_seq, "0");
    assert_eq!(qtys(&stale.bids)[0], 5, "the gapped delta must not apply");

    market.reset(20);
    let recovered = next_view(&mut sub, "view after the reset").await;
    assert!(recovered.available);
    assert_eq!(recovered.book_seq, "6");
}

#[tokio::test]
async fn sequence_zero_snapshot_applies_the_next_contiguous_delta() {
    let market = Market::spawn(600).await;
    market.update(|book| book.seq = 0);
    let client = market.client();
    let mut sub = book(&client, Some(10), None).await;
    market.await_subscribed(20).await;
    next_view(&mut sub, "first view").await;

    market.send(20, 0, 1, &Side::from([(BEST_BID, 8)]), &Side::new(), false);
    let updated = next_view(&mut sub, "view after a delta").await;

    assert_eq!(updated.book_seq, "1");
    assert_eq!(qtys(&updated.bids)[0], 8);
    assert_eq!(market.snapshots(), [20]);
}

#[tokio::test]
async fn unavailable_book_stays_unknown_then_recovers_trimmed() {
    let market = Market::spawn(600).await;
    market.update(|book| book.available = false);
    let client = market.client();
    let mut sub = book(&client, Some(10), None).await;
    market.await_subscribed(20).await;
    let unknown = next_view(&mut sub, "first view").await;
    assert!(!unknown.available);
    assert_eq!(unknown.depth, 10);
    assert!(unknown.bids.is_empty());

    // A reset delta carries no availability: the view stays unavailable.
    market.send(20, 0, 101, &Side::from([(BEST_BID, 5)]), &Side::new(), true);
    let still = next_view(&mut sub, "view after a reset").await;
    assert!(!still.available);

    market.update(|book| book.available = true);
    let recovered = next_view(&mut sub, "view after the book came back").await;
    assert!(recovered.available);
    assert_eq!(recovered.bids.len(), 10);
    assert_eq!(recovered.asks.len(), 10);
    assert_eq!(market.snapshots(), [20, 20]);
}

#[tokio::test]
async fn reset_delta_replaces_the_book_and_stays_trimmed() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = book(&client, Some(2), None).await;
    market.await_subscribed(20).await;
    next_view(&mut sub, "first view").await;
    let prices: Side = (0..20).map(|i| (BEST_BID - i * UNIT, 3)).collect();
    market.send(20, 0, 500, &prices, &Side::new(), true);
    let view = next_view(&mut sub, "view after a reset").await;
    assert_eq!(ticks(&view.bids), [BEST_BID, BEST_BID - UNIT]);
    assert!(view.asks.is_empty());
    assert_eq!(view.book_seq, "500");
}

#[tokio::test]
async fn coarse_bucket_aggregates_the_tier_then_trims_to_the_depth() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = book(&client, Some(2), Some("5")).await;
    market.await_subscribed(20).await;
    let view = next_view(&mut sub, "first view").await;
    // Bids floor to 2000 (one level) and 1995 (five levels); asks ceil to 2005 and 2010.
    assert_eq!(ticks(&view.bids), [2000 * UNIT, 1995 * UNIT]);
    assert_eq!(qtys(&view.bids), [5, 25]);
    assert_eq!(ticks(&view.asks), [2005 * UNIT, 2010 * UNIT]);
    assert_eq!(qtys(&view.asks), [25, 25]);

    market.publish(|book| {
        book.bids.insert(BEST_BID - UNIT, 15);
    });
    let updated = next_view(&mut sub, "view after a delta").await;
    assert_eq!(qtys(&updated.bids), [5, 35]);
}

#[tokio::test]
async fn coarse_bucket_above_the_price_shows_the_zero_bid_at_a_trimmed_depth() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = book(&client, Some(10), Some("100000")).await;
    let view = next_view(&mut sub, "first view").await;
    assert_eq!(ticks(&view.bids), [0]);
    assert_eq!(
        qtys(&view.bids),
        [5 * 20],
        "every tier level floors into it"
    );
    assert_eq!(ticks(&view.asks), [100000 * UNIT]);
}

// Refused before it reaches the book, which waits for the next reset, still open.
#[tokio::test]
async fn zero_price_outside_the_trimmed_view_waits_for_the_next_reset() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = book(&client, Some(10), None).await;
    market.await_subscribed(20).await;
    let first = next_view(&mut sub, "first view").await;

    market.send(20, 100, 101, &Side::from([(0, 5)]), &Side::new(), false);
    let stale = next_view(&mut sub, "view after the refused delta").await;
    assert!(!stale.available);
    assert_eq!(stale.book_seq, first.book_seq);
    assert_eq!(ticks(&stale.bids), ticks(&first.bids));
    assert!(sub.err().is_none(), "{:?}", sub.err());

    market.update(|book| book.seq = 101);
    market.reset(20);
    let recovered = next_view(&mut sub, "view after the reset").await;
    assert!(recovered.available);
    assert_eq!(recovered.book_seq, "101");
    assert_eq!(market.snapshots(), [20]);
}

#[tokio::test]
async fn reconnect_stays_on_the_tier_and_refetches_at_it() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = book(&client, Some(10), None).await;
    market.await_subscribed(20).await;
    next_view(&mut sub, "first view").await;

    market.ws.drop_connection(&channel_for(20));
    market.await_subscribed(20).await;
    let refreshed = next_view(&mut sub, "view after the reconnect").await;

    assert_eq!(market.snapshots(), [20, 20]);
    assert_eq!(refreshed.bids.len(), 10);
}

#[tokio::test]
async fn raw_deltas_at_a_published_tier_are_delivered() {
    for tier in TIERS {
        let market = Market::spawn(600).await;
        let client = market.client();
        let mut sub = client
            .orderbook
            .subscribe_deltas(1, Some(tier))
            .await
            .unwrap();
        market.await_subscribed(tier).await;
        market.publish(|book| {
            book.bids.insert(BEST_BID, 7);
        });
        let Some(polyester::realtime::SubscriptionEvent::Publication(delta)) =
            tokio::time::timeout(WAIT, sub.recv())
                .await
                .expect("no raw delta on a published tier")
        else {
            panic!("no raw delta publication");
        };
        assert_eq!(market.delivered(tier), 1);
        assert_eq!((delta.book_seq_start, delta.book_seq_end), (100, 101));
        assert_eq!(delta.bids.len(), 1);
        assert_eq!(delta.bids[0].qty_scaled, 7);
    }
}

#[tokio::test]
async fn raw_deltas_at_an_unpublished_depth_are_refused() {
    for depth in [5u32, 10, 25, 100, 501, 1000, 0] {
        let market = Market::spawn(600).await;
        let client = market.client();
        let refused = client
            .orderbook
            .subscribe_deltas(1, Some(depth))
            .await
            .err()
            .unwrap_or_else(|| panic!("depth {depth} was accepted"));
        assert!(
            matches!(&refused, Error::Validation(_))
                && refused.to_string().contains("1, 20, 50, 200, 500"),
            "{refused:?}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(market.connections(), 0, "depth {depth} reached the server");
    }
}

#[tokio::test]
async fn raw_snapshot_serves_every_depth_tier() {
    // Bids stay above zero for 1999 levels below the best bid.
    const LEVELS: u32 = 1999;
    for depth in DEPTH_TIERS {
        let market = Market::spawn(i64::from(LEVELS)).await;
        let client = market.client();
        let snapshot = client.orderbook.get("BTC-USDT", Some(depth)).await.unwrap();
        assert_eq!(market.wire_depths(), [depth], "sent as its tier");
        assert_eq!(snapshot.depth, depth, "the tier served");
        assert_eq!(snapshot.bids.len(), depth.min(LEVELS) as usize);
        assert_eq!(snapshot.asks.len(), depth.min(LEVELS) as usize);
        assert_eq!(snapshot.book_epoch, "3");
        assert_eq!(snapshot.book_seq, "100");
        assert_eq!(market.connections(), 0);
    }
}

// A snapshot sends its depth as its tier and reports the tier served; `None`
// sends no tier, the server's default of 50, and reports 50.
#[tokio::test]
async fn snapshot_sends_the_depth_as_its_tier() {
    for (depth, wire, want) in [
        (Some(1), 1, 1),
        (Some(5), 5, 5),
        (Some(20), 20, 20),
        (None, 0, 50),
        (Some(500), 500, 500),
    ] {
        let market = Market::spawn(1100).await;
        let client = market.client();
        let snapshot = client.orderbook.get("BTC-USDT", depth).await.unwrap();
        assert_eq!(market.wire_depths(), [wire], "depth {depth:?}");
        assert_eq!(snapshot.depth, want, "depth {depth:?}");
        assert_eq!(snapshot.bids.len(), want as usize, "depth {depth:?}");
        // Snapshot levels keep the market they were read for.
        let price = snapshot.bids[0].price.as_ref().unwrap();
        assert_eq!(price.symbol(), Some("BTC-USDT"));
        assert_eq!(
            snapshot.asks[0].qty.as_ref().unwrap().symbol(),
            Some("BTC-USDT")
        );
    }
}

// A depth that is no tier, 0 included (only `None` asks for the default), is
// refused before anything is sent.
#[tokio::test]
async fn a_depth_that_is_no_tier_is_refused_before_sending() {
    for depth in [0, 2, 15, 21, 501, 2500, 5001, u32::MAX] {
        let market = Market::spawn(10).await;
        let client = market.client();
        let refused = client.orderbook.get("BTC-USDT", Some(depth)).await;
        assert!(
            matches!(&refused, Err(Error::Validation(message)) if message.contains("no depth tier")),
            "depth {depth}: {refused:?}"
        );
        assert!(market.wire_depths().is_empty(), "depth {depth} was sent");
    }
}

// A snapshot of an unavailable book has epoch 0 and names the tier served.
#[tokio::test]
async fn unavailable_snapshot_reports_epoch_zero() {
    let market = Market::spawn(10).await;
    market.update(|book| book.available = false);
    let snapshot = market
        .client()
        .orderbook
        .get("BTC-USDT", Some(20))
        .await
        .unwrap();
    assert!(!snapshot.available);
    assert_eq!(snapshot.book_epoch, "0");
    assert_eq!(snapshot.depth, 20);
}

// A snapshot that names no tier, a tier this SDK does not know, or another
// tier than the one asked for breaks the contract: it is refused, never read
// as the depth requested.
#[tokio::test]
async fn a_snapshot_of_another_or_no_tier_is_refused() {
    for (asked, served) in [
        (Some(20), DepthTier::DEPTH_UNSPECIFIED.into()),
        (Some(20), buffa::EnumValue::from(99)),
        (Some(20), DepthTier::DEPTH_50.into()),
        (None, DepthTier::DEPTH_20.into()),
        (Some(5000), DepthTier::DEPTH_1000.into()),
    ] {
        let market = Market::spawn(10).await;
        market.update(|book| book.served_tier = Some(served));
        let got = market.client().orderbook.get("BTC-USDT", asked).await;
        assert!(
            matches!(&got, Err(Error::ResponseContract { .. })),
            "asked {asked:?}, served {served:?}: {got:?}"
        );
    }
}

// A managed book stitches its stream only onto a snapshot of the tier it
// rides: a snapshot of another tier, at the start or on a refresh, fails the
// subscription, and no view is built from it.
#[tokio::test]
async fn a_managed_book_refuses_a_snapshot_of_another_tier() {
    let market = Market::spawn(30).await;
    market.update(|book| book.served_tier = Some(DepthTier::DEPTH_50.into()));
    let started = market
        .client()
        .orderbook
        .create_subscription(CreateSubscriptionOptions {
            symbol: "BTC-USDT".into(),
            depth: Some(10),
            ..Default::default()
        })
        .await;
    assert!(
        matches!(&started, Err(Error::ResponseContract { .. })),
        "{:?}",
        started.as_ref().err()
    );

    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = book(&client, Some(10), None).await;
    market.await_subscribed(20).await;
    next_view(&mut sub, "first view").await;
    market.update(|book| book.served_tier = Some(DepthTier::DEPTH_500.into()));
    market.ws.drop_connection(&channel_for(20));
    match tokio::time::timeout(WAIT, sub.updates().recv()).await {
        Ok(None) => {}
        Ok(Some(view)) => panic!("a view was built from the refreshed wrong tier: {view:?}"),
        Err(_) => panic!("the subscription neither failed nor delivered within {WAIT:?}"),
    }
    assert!(
        matches!(sub.err(), Some(Error::ResponseContract { .. })),
        "{:?}",
        sub.err()
    );
}

// ---------------------------------------------------------------- resets and stale snapshots

/// `(book_seq, available, best bid quantity)` of a view.
fn seen(view: &OrderbookData) -> (String, bool, i64) {
    (
        view.book_seq.clone(),
        view.available,
        qtys(&view.bids).first().copied().unwrap_or(0),
    )
}

fn bid(qty: i64) -> Side {
    Side::from([(BEST_BID, qty)])
}

async fn expect_view(sub: &mut Subscription, what: &str, want: (&str, bool, i64)) {
    let got = seen(&next_view(sub, what).await);
    assert_eq!(got, (want.0.to_owned(), want.1, want.2), "{what}");
}

/// A book at epoch 7, sequence 100, its best bid 100, then at 101 with 101.
async fn open_epoch_book(market: &Market, client: &Client) -> Subscription {
    market.update(|book| {
        book.epoch = 7;
        book.seq = 100;
        book.bids.insert(BEST_BID, 100);
    });
    let mut sub = book(client, Some(10), None).await;
    market.await_subscribed(20).await;
    expect_view(&mut sub, "first view", ("100", true, 100)).await;
    market.send(20, 100, 101, &bid(101), &Side::new(), false);
    expect_view(&mut sub, "view of 101", ("101", true, 101)).await;
    sub
}

/// Closes the socket; the resubscribe recovers nothing, so the book reads a
/// snapshot again.
async fn reconnect(market: &Market) {
    market.ws.drop_connection(&channel_for(20));
    market.await_subscribed(20).await;
}

#[tokio::test]
async fn a_live_reset_whose_sequence_restarts_replaces_the_book() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = open_epoch_book(&market, &client).await;
    market.send(20, 0, 1, &bid(1), &Side::new(), true);
    expect_view(&mut sub, "view of the reset", ("1", true, 1)).await;
    market.send(20, 1, 2, &bid(2), &Side::new(), false);
    expect_view(&mut sub, "view after the reset", ("2", true, 2)).await;
}

#[tokio::test]
async fn a_live_reset_whose_sequence_restarts_ends_a_gap() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = open_epoch_book(&market, &client).await;
    market.send(20, 105, 106, &bid(106), &Side::new(), false);
    expect_view(&mut sub, "view of the gap", ("101", false, 101)).await;
    market.send(20, 0, 1, &bid(1), &Side::new(), true);
    expect_view(&mut sub, "view of the reset", ("1", true, 1)).await;
    market.send(20, 1, 2, &bid(2), &Side::new(), false);
    expect_view(&mut sub, "view after the reset", ("2", true, 2)).await;
}

#[tokio::test]
async fn a_live_reset_at_the_book_sequence_replaces_the_book() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = open_epoch_book(&market, &client).await;
    market.send(20, 101, 101, &bid(7), &Side::new(), true);
    expect_view(&mut sub, "view of the reset", ("101", true, 7)).await;
}

#[tokio::test]
async fn two_live_resets_in_a_row_each_replace_the_book() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = open_epoch_book(&market, &client).await;
    market.send(20, 0, 1, &bid(1), &Side::new(), true);
    expect_view(&mut sub, "view of the first reset", ("1", true, 1)).await;
    market.send(20, 0, 1, &bid(3), &Side::new(), true);
    expect_view(&mut sub, "view of the second reset", ("1", true, 3)).await;
    market.send(20, 1, 2, &bid(2), &Side::new(), false);
    expect_view(&mut sub, "view after the resets", ("2", true, 2)).await;
}

/// Refreshes the book from a snapshot at 101, as it is, while `deltas`
/// (start, end, best bid, reset) arrive: they are buffered behind it.
async fn deltas_during_refresh(
    market: &Market,
    sub: &Subscription,
    deltas: &[(u64, u64, i64, bool)],
) {
    market.update(|book| {
        book.seq = 101;
        book.bids.insert(BEST_BID, 101);
        book.snapshot_delay = Some(Duration::from_millis(300));
    });
    let send = async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        for &(start, end, qty, reset) in deltas {
            market.send(20, start, end, &bid(qty), &Side::new(), reset);
        }
    };
    let (refreshed, ()) = tokio::join!(sub.refresh_snapshot(), send);
    refreshed.unwrap();
}

#[tokio::test]
async fn a_buffered_reset_after_one_past_the_snapshot_replaces_the_book() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = open_epoch_book(&market, &client).await;
    deltas_during_refresh(&market, &sub, &[(0, 150, 150, true), (0, 150, 7, true)]).await;
    expect_view(&mut sub, "view after the refresh", ("150", true, 7)).await;
    market.send(20, 150, 151, &bid(8), &Side::new(), false);
    expect_view(&mut sub, "view of 151", ("151", true, 8)).await;
}

#[tokio::test]
async fn a_buffered_reset_restarting_lower_after_one_past_the_snapshot_applies() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = open_epoch_book(&market, &client).await;
    deltas_during_refresh(
        &market,
        &sub,
        &[(0, 150, 150, true), (0, 1, 1, true), (1, 2, 2, false)],
    )
    .await;
    expect_view(&mut sub, "view after the refresh", ("2", true, 2)).await;
}

#[tokio::test]
async fn control_a_buffered_stale_reset_before_any_applied_update_is_dropped() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = open_epoch_book(&market, &client).await;
    deltas_during_refresh(&market, &sub, &[(100, 101, 9, false), (0, 50, 50, true)]).await;
    expect_view(&mut sub, "view after the refresh", ("101", true, 101)).await;
}

#[tokio::test]
async fn control_a_live_reset_to_a_higher_sequence_replaces_the_book() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = open_epoch_book(&market, &client).await;
    market.send(20, 0, 200, &bid(200), &Side::new(), true);
    expect_view(&mut sub, "view of the reset", ("200", true, 200)).await;
    market.send(20, 200, 201, &bid(201), &Side::new(), false);
    expect_view(&mut sub, "view after the reset", ("201", true, 201)).await;
}

#[tokio::test]
async fn a_reconnect_snapshot_behind_the_book_in_its_epoch_is_not_published() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = open_epoch_book(&market, &client).await;
    // The snapshot read after the reconnect still answers the book at 100.
    reconnect(&market).await;
    market.send(20, 101, 102, &bid(102), &Side::new(), false);
    expect_view(&mut sub, "view after the reconnect", ("102", true, 102)).await;
    assert_eq!(market.snapshots(), [20, 20]);
    assert!(sub.err().is_none(), "{:?}", sub.err());
}

#[tokio::test]
async fn a_reconnect_snapshot_of_an_older_epoch_is_not_published() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = open_epoch_book(&market, &client).await;
    // An older epoch is older whatever its sequence.
    market.update(|book| {
        book.epoch = 6;
        book.seq = 5000;
        book.bids.insert(BEST_BID, 5000);
    });
    reconnect(&market).await;
    market.send(20, 101, 102, &bid(102), &Side::new(), false);
    expect_view(&mut sub, "view after the reconnect", ("102", true, 102)).await;
    assert_eq!(market.snapshots(), [20, 20]);
    assert!(sub.err().is_none(), "{:?}", sub.err());
}

#[tokio::test]
async fn a_book_kept_over_a_stale_snapshot_still_detects_a_gap() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = open_epoch_book(&market, &client).await;
    reconnect(&market).await;
    // The stream moved on while the socket was down.
    market.send(20, 104, 105, &bid(105), &Side::new(), false);
    expect_view(&mut sub, "view of the gap", ("101", false, 101)).await;
    market.send(20, 0, 1, &bid(1), &Side::new(), true);
    expect_view(&mut sub, "view of the reset", ("1", true, 1)).await;
}

#[tokio::test]
async fn a_manual_refresh_behind_the_book_keeps_the_book() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = open_epoch_book(&market, &client).await;
    sub.refresh_snapshot().await.unwrap();
    market.send(20, 101, 102, &bid(102), &Side::new(), false);
    expect_view(&mut sub, "view after the refresh", ("102", true, 102)).await;
}

#[tokio::test]
async fn control_a_newer_epoch_snapshot_at_a_lower_sequence_replaces_the_book() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = open_epoch_book(&market, &client).await;
    market.update(|book| {
        book.epoch = 8;
        book.seq = 5;
        book.bids.insert(BEST_BID, 5);
    });
    reconnect(&market).await;
    expect_view(&mut sub, "view after the reconnect", ("5", true, 5)).await;
    market.send(20, 5, 6, &bid(6), &Side::new(), false);
    expect_view(&mut sub, "view of 6", ("6", true, 6)).await;
}

#[tokio::test]
async fn control_a_newer_snapshot_in_the_same_epoch_replaces_the_book() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = open_epoch_book(&market, &client).await;
    market.update(|book| {
        book.seq = 150;
        book.bids.insert(BEST_BID, 150);
    });
    reconnect(&market).await;
    expect_view(&mut sub, "view after the reconnect", ("150", true, 150)).await;
}

#[tokio::test]
async fn a_stale_snapshot_after_an_unavailable_one_is_not_published() {
    let market = Market::spawn(600).await;
    let client = market.client();
    let mut sub = open_epoch_book(&market, &client).await;
    market.update(|book| book.available = false);
    sub.refresh_snapshot().await.unwrap();
    expect_view(&mut sub, "unavailable view", ("100", false, 0)).await;
    // Available again, but behind the book last shown available.
    market.update(|book| {
        book.available = true;
        book.seq = 99;
    });
    sub.refresh_snapshot().await.unwrap();
    market.update(|book| {
        book.seq = 120;
        book.bids.insert(BEST_BID, 120);
    });
    sub.refresh_snapshot().await.unwrap();
    expect_view(&mut sub, "view of the newer snapshot", ("120", true, 120)).await;
}
