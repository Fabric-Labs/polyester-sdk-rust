//! `wait_for_order_trades_complete` over local GetOrder execution pages.
//!
//! A schedule of polls answers GetOrder: a request without a page token starts
//! the next poll (the last one repeats), and page `i` of a poll is requested
//! with page token `t<i>`. Pages can be slow, never answer, or point back at an
//! earlier page token.
//!
//! The tests that bound how long a wait takes run on Tokio's paused clock:
//! the wait's deadline, the server's delays and stalls, and the client's HTTP
//! timeout are all Tokio timers, so the clock moves only from one of them to
//! the next. A deadline the wait honours is the first timer to fire, and the
//! time it returns at is the wait's own, however slow the runner.
//!
//! Each client signs with its own key id, and each schedule of
//! [`l2_wait_random_schedules`] runs on a runtime of its own: the signing
//! timestamps and the HTTP timeout are counted on the real clock, which a
//! shared paused clock would run far ahead of.

use super::hardening_support::{GET_ORDER_PATH, HttpScript, MockHttpServer};
use buffa::Message as _;
use polyester::models::{GetOrderResult, OrderKey};
use polyester::proto::orders::v1::{
    GetOrderRequest, GetOrderResponse, Order, OrderStatus, OrderTransfer, UserTrade,
};
use polyester::{Client, Config, Error};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::time::Instant;

const TEST_KEY: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
/// Far above every wait timeout below: a page read that outlives its wait
/// ends at this timeout, with the HTTP timeout's error, not the wait's.
const HTTP_TIMEOUT: Duration = Duration::from_secs(5);
const TIMEOUT_MESSAGE: &str = "timed out waiting for order trades";

#[derive(Clone, Debug, Default)]
struct Page {
    trades: Vec<i64>,
    /// The page's settlement legs, each one a leg of match 77.
    transfers: Vec<Leg>,
    next: String,
    complete: bool,
    delay: Duration,
    hang: bool,
}

/// A settlement leg by its leg key: `(tx_id, account_code, is_debit)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Leg {
    tx_id: &'static str,
    account_code: i32,
    is_debit: bool,
}

/// A leg of the Trading account, its side read from its name: a `-quote`
/// leg debits, any other credits.
fn trading_leg(tx_id: &'static str) -> Leg {
    Leg {
        tx_id,
        account_code: 301,
        is_debit: tx_id.ends_with("-quote"),
    }
}

fn page(trades: &[i64], next: &str, complete: bool) -> Page {
    Page {
        trades: trades.to_vec(),
        next: next.into(),
        complete,
        ..Default::default()
    }
}

#[derive(Default)]
struct ServerState {
    poll: usize,
    /// Polls started after the first.
    reads: usize,
    started: bool,
    arrivals: Vec<Instant>,
}

struct TradesServer {
    http: MockHttpServer,
    state: Arc<Mutex<ServerState>>,
}

impl TradesServer {
    async fn spawn(cum: i64, polls: Vec<Vec<Page>>) -> Self {
        Self::spawn_with_statuses(cum, polls, vec![]).await
    }

    /// `statuses` is the order's status on each poll, the last one repeating;
    /// the order reads `Filled` when it is empty.
    async fn spawn_with_statuses(
        cum: i64,
        polls: Vec<Vec<Page>>,
        statuses: Vec<OrderStatus>,
    ) -> Self {
        let state = Arc::new(Mutex::new(ServerState::default()));
        let handler_state = state.clone();
        let http = MockHttpServer::spawn(move |req| {
            if req.path != GET_ORDER_PATH {
                return HttpScript::NotFound;
            }
            let request = GetOrderRequest::decode_from_slice(&req.body).expect("GetOrderRequest");
            let token = request.page_token.clone();
            let mut state = handler_state.lock().unwrap();
            state.arrivals.push(Instant::now());
            if token.is_empty() {
                if state.started {
                    state.reads += 1;
                    if state.poll < polls.len() - 1 {
                        state.poll += 1;
                    }
                }
                state.started = true;
            }
            let pages = &polls[state.poll];
            let status = statuses
                .get(state.reads.min(statuses.len().saturating_sub(1)))
                .copied()
                .unwrap_or(OrderStatus::Filled);
            let index: usize = if token.is_empty() {
                0
            } else {
                token.trim_start_matches('t').parse().expect("page token")
            };
            let page = &pages[index];
            if page.hang {
                return HttpScript::NeverRespond {
                    stall: Duration::from_secs(30),
                };
            }
            let response = GetOrderResponse {
                order: Some(Order {
                    order_id: 1,
                    symbol_id: 1,
                    status: status.into(),
                    cum_qty_scaled: cum,
                    ..Default::default()
                })
                .into(),
                next_page_token: page.next.clone(),
                executions_complete: page.complete,
                trades: page
                    .trades
                    .iter()
                    .enumerate()
                    .map(|(i, qty)| UserTrade {
                        symbol_id: 1,
                        order_id: 1,
                        match_id: (1000 * index + i + 1) as u64,
                        qty_scaled: *qty,
                        ..Default::default()
                    })
                    .collect(),
                transfers: page
                    .transfers
                    .iter()
                    .enumerate()
                    .map(|(i, leg)| OrderTransfer {
                        match_id: 77,
                        symbol_id: 1,
                        asset_id: i as u32 + 1,
                        is_debit: leg.is_debit,
                        account_code: leg.account_code.into(),
                        tx_id: leg.tx_id.into(),
                        ..Default::default()
                    })
                    .collect(),
                ..Default::default()
            };
            HttpScript::RawAfter {
                delay: page.delay,
                status: 200,
                headers: vec![("Content-Type".into(), "application/proto".into())],
                body: response.encode_to_bytes().to_vec(),
            }
        })
        .await;
        Self { http, state }
    }

    /// A client signing with an API key id of its own. Timestamps are
    /// allocated per key id on the real clock, and a key that ran out of them
    /// waits on a Tokio timer: on the paused clock that wait would carry the
    /// clock to the wait's deadline while the real clock catches up, and
    /// schedules sharing a key would mostly time out. A client's own key
    /// never signs enough requests to run out.
    fn client(&self) -> Client {
        static CLIENTS: AtomicUsize = AtomicUsize::new(0);
        let key_id = format!(
            "ak_order_trades_wait_{}",
            CLIENTS.fetch_add(1, Ordering::Relaxed)
        );
        Client::new(Config {
            api_url: Some(self.http.base_url()),
            api_key_id: Some(key_id),
            api_private_key: Some(TEST_KEY.into()),
            hydrate_catalogs: false,
            timeout: HTTP_TIMEOUT,
            ..Default::default()
        })
        .expect("client")
    }

    fn arrivals(&self) -> Vec<Instant> {
        self.state.lock().unwrap().arrivals.clone()
    }
}

async fn wait_trades(client: &Client, timeout: Duration) -> polyester::Result<GetOrderResult> {
    client
        .orders
        .wait_for_order_trades_complete(OrderKey::OrderId("ord_2".into()), timeout)
        .await
}

fn trade_qtys(result: &GetOrderResult) -> Vec<i64> {
    result
        .trades
        .iter()
        .filter_map(|trade| trade.qty.as_ref().map(|qty| qty.as_scaled()))
        .collect()
}

fn is_wait_timeout(error: &Error) -> bool {
    error.to_string().contains(TIMEOUT_MESSAGE)
}

/// The result carries the server's executions_complete from the read it was
/// assembled from, whether that read had one page or several.
#[tokio::test]
async fn l2_wait_keeps_the_final_reads_executions_complete() {
    let cases: Vec<(&str, Vec<Vec<Page>>, bool)> = vec![
        ("single page", vec![vec![page(&[100], "", true)]], true),
        (
            "terminal page of three",
            vec![vec![
                page(&[40], "t1", true),
                page(&[20], "t2", true),
                page(&[40], "", true),
            ]],
            true,
        ),
        (
            "recorded on a later poll",
            vec![
                vec![page(&[40], "t1", false), page(&[], "", false)],
                vec![page(&[40], "t1", true), page(&[60], "", true)],
            ],
            true,
        ),
        (
            "server still reports incomplete",
            vec![vec![page(&[50], "t1", false), page(&[50], "", false)]],
            false,
        ),
    ];
    for (name, polls, want) in cases {
        let server = TradesServer::spawn(100, polls).await;
        let result = wait_trades(&server.client(), Duration::from_secs(2))
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(trade_qtys(&result).iter().sum::<i64>(), 100, "{name}");
        assert_eq!(result.executions_complete, want, "{name}");
    }
}

/// One case of [`l2_wait_requires_a_terminal_order`]: the order's `cum_qty`,
/// its recorded trades, its status on each poll (the last one repeating), and
/// the status of the read the wait returns, `None` when it must time out.
struct TerminalCase {
    name: &'static str,
    cum: i64,
    trades: Vec<i64>,
    statuses: Vec<OrderStatus>,
    want_status: Option<&'static str>,
}

/// The wait reports completion only for a terminal order (filled, canceled or
/// rejected) whose recorded trades add up to its cum_qty. executions_complete
/// alone is not enough: it is also true for a working order whose fills so far
/// are all recorded. The Go and Python SDKs run the same cases.
#[tokio::test]
async fn l2_wait_requires_a_terminal_order() {
    const WORKING: OrderStatus = OrderStatus::Working;
    const FILLED: OrderStatus = OrderStatus::Filled;
    const CANCELED: OrderStatus = OrderStatus::Canceled;
    const REJECTED: OrderStatus = OrderStatus::Rejected;
    let cases = vec![
        TerminalCase {
            name: "partially filled working order",
            cum: 40,
            trades: vec![40],
            statuses: vec![WORKING],
            want_status: None,
        },
        TerminalCase {
            name: "terminal fully filled order",
            cum: 100,
            trades: vec![60, 40],
            statuses: vec![FILLED],
            want_status: Some("filled"),
        },
        TerminalCase {
            name: "terminal canceled order with partial fills",
            cum: 40,
            trades: vec![40],
            statuses: vec![CANCELED],
            want_status: Some("canceled"),
        },
        TerminalCase {
            name: "terminal order with no fills",
            cum: 0,
            trades: vec![],
            statuses: vec![REJECTED],
            want_status: Some("rejected"),
        },
        TerminalCase {
            name: "partially filled order canceled on a later poll",
            cum: 40,
            trades: vec![40],
            statuses: vec![WORKING, WORKING, CANCELED],
            want_status: Some("canceled"),
        },
    ];
    for case in cases {
        let name = case.name;
        let server = TradesServer::spawn_with_statuses(
            case.cum,
            vec![vec![page(&case.trades, "", true)]],
            case.statuses,
        )
        .await;
        let result = wait_trades(&server.client(), Duration::from_millis(500)).await;
        match (case.want_status, result) {
            (Some(want), Ok(result)) => {
                let status = result.order.as_ref().map(|order| order.status.as_str());
                assert_eq!(status, Some(want), "{name}");
                assert_eq!(trade_qtys(&result), case.trades, "{name}");
                assert!(result.executions_complete, "{name}");
            }
            (Some(_), Err(error)) => panic!("{name}: want completion, got {error}"),
            (None, Err(error)) => assert!(is_wait_timeout(&error), "{name}: {error}"),
            (None, Ok(result)) => panic!(
                "{name}: wait reported a {:?} order complete",
                result.order.map(|order| order.status)
            ),
        }
    }
}

#[tokio::test]
async fn l2_wait_follows_fast_pages() {
    let server = TradesServer::spawn(
        100,
        vec![vec![
            page(&[10], "t1", true),
            page(&[20], "t2", true),
            page(&[30], "t3", true),
            page(&[40], "", true),
        ]],
    )
    .await;
    let result = wait_trades(&server.client(), Duration::from_secs(1))
        .await
        .expect("wait");
    assert_eq!(trade_qtys(&result), vec![10, 20, 30, 40]);
}

fn transfer_tx_ids(result: &GetOrderResult) -> Vec<&str> {
    result
        .transfers
        .iter()
        .map(|leg| leg.tx_id.as_str())
        .collect()
}

fn legs(trades: &[i64], transfers: &[&'static str], next: &str, complete: bool) -> Page {
    Page {
        transfers: transfers.iter().copied().map(trading_leg).collect(),
        ..page(trades, next, complete)
    }
}

fn leg_keys(result: &GetOrderResult) -> Vec<(&str, i32, bool)> {
    result
        .transfers
        .iter()
        .map(|leg| (leg.tx_id.as_str(), leg.account_code, leg.is_debit))
        .collect()
}

/// A leg is identified by `(tx_id, account_code, is_debit)`: legs that share a
/// `tx_id` but differ in `is_debit` or `account_code` are different legs, all
/// kept, while a later page's copy of the same leg is kept once.
#[tokio::test]
async fn l2_wait_keys_each_settlement_leg_by_tx_id_account_and_side() {
    let leg = |tx_id, account_code, is_debit| Leg {
        tx_id,
        account_code,
        is_debit,
    };
    let pages = vec![
        Page {
            transfers: vec![leg("tx-7", 301, true)],
            ..page(&[60], "t1", true)
        },
        Page {
            transfers: vec![
                // The same leg again: kept once.
                leg("tx-7", 301, true),
                // Same tx_id, the other side: a different leg.
                leg("tx-7", 301, false),
                // Same tx_id and side, another account bucket: a different leg.
                leg("tx-7", 300, true),
                // Another transfer, same account bucket and side: a different leg.
                leg("tx-8", 301, true),
            ],
            ..page(&[40], "", true)
        },
    ];
    let server = TradesServer::spawn(100, vec![pages]).await;
    let result = wait_trades(&server.client(), Duration::from_secs(2))
        .await
        .expect("wait");
    assert_eq!(
        leg_keys(&result),
        vec![
            ("tx-7", 301, true),
            ("tx-7", 301, false),
            ("tx-7", 300, true),
            ("tx-8", 301, true),
        ]
    );
}

/// The contract repeats a match's settlement legs on every execution page
/// that holds one of its fills: a leg whose key `(tx_id, account_code,
/// is_debit)` an earlier page carried is the same leg, kept once where it
/// first appeared. Legs within one page and legs with distinct keys are all
/// kept. Every leg names its transfer: a leg without a `tx_id` breaks the
/// contract.
#[tokio::test]
async fn l2_wait_keeps_each_settlement_leg_once_across_pages() {
    let cases: Vec<(&str, Vec<Page>, Vec<&str>)> = vec![
        (
            "one match on two pages",
            vec![
                legs(&[60], &["tx-77-base", "tx-77-quote"], "t1", true),
                legs(&[40], &["tx-77-base", "tx-77-quote"], "", true),
            ],
            vec!["tx-77-base", "tx-77-quote"],
        ),
        (
            "distinct legs on each page",
            vec![
                legs(&[60], &["tx-1-base", "tx-1-quote"], "t1", true),
                legs(&[40], &["tx-2-base", "tx-2-quote"], "", true),
            ],
            vec!["tx-1-base", "tx-1-quote", "tx-2-base", "tx-2-quote"],
        ),
        (
            "a repeat after a new leg keeps the first position",
            vec![
                legs(&[50], &["tx-a"], "t1", true),
                legs(&[30], &["tx-b", "tx-a"], "t2", true),
                legs(&[20], &["tx-a", "tx-b", "tx-c"], "", true),
            ],
            vec!["tx-a", "tx-b", "tx-c"],
        ),
        (
            "a new leg beside a repeated one is kept",
            vec![
                legs(&[60], &["tx-y", "tx-x"], "t1", true),
                legs(&[40], &["tx-z", "tx-x"], "", true),
            ],
            vec!["tx-y", "tx-x", "tx-z"],
        ),
    ];
    for (name, pages, want) in cases {
        let server = TradesServer::spawn(100, vec![pages]).await;
        let result = wait_trades(&server.client(), Duration::from_secs(2))
            .await
            .unwrap_or_else(|err| panic!("{name}: {err}"));
        assert_eq!(transfer_tx_ids(&result), want, "{name}");
        assert_eq!(trade_qtys(&result).iter().sum::<i64>(), 100, "{name}");
    }
}

/// Four 35 ms pages need about 140 ms; a 50 ms wait must time out.
#[tokio::test]
async fn l2_wait_times_out_across_slow_pages() {
    let pages = (0..4)
        .map(|i| Page {
            delay: Duration::from_millis(35),
            ..page(&[25], if i < 3 { ["t1", "t2", "t3"][i] } else { "" }, true)
        })
        .collect();
    let server = TradesServer::spawn(100, vec![pages]).await;
    let started = Instant::now();
    match wait_trades(&server.client(), Duration::from_millis(50)).await {
        Ok(result) => panic!(
            "wait with a 50 ms timeout succeeded after {:?} with {} trades",
            started.elapsed(),
            result.trades.len()
        ),
        Err(error) => assert!(is_wait_timeout(&error), "{error}"),
    }
}

/// A page still in flight at the timeout is abandoned, not awaited until the
/// HTTP timeout ends it. On the paused clock the wait returns at its own
/// deadline; a wait that awaited the page would return at the 5 s HTTP
/// timeout, with that timeout's error.
#[tokio::test(start_paused = true)]
async fn l2_wait_abandons_a_page_at_its_timeout() {
    let server = TradesServer::spawn(
        100,
        vec![vec![
            page(&[40], "t1", false),
            Page {
                hang: true,
                ..Default::default()
            },
        ]],
    )
    .await;
    let timeout = Duration::from_millis(100);
    let started = Instant::now();
    let error = wait_trades(&server.client(), timeout)
        .await
        .expect_err("wait succeeded on a page that never answers");
    let elapsed = started.elapsed();
    assert!(
        elapsed <= timeout,
        "wait with a {timeout:?} timeout returned after {elapsed:?}: {error}"
    );
    assert!(is_wait_timeout(&error), "{error}");
}

/// A next_page_token that repeats an earlier page token would page until the
/// timeout: the wait stops at once with a response contract error.
#[tokio::test]
async fn l2_wait_rejects_a_repeated_page_token() {
    let server = TradesServer::spawn(
        100,
        vec![vec![
            page(&[10], "t1", false),
            page(&[10], "t2", false),
            page(&[10], "t1", false),
        ]],
    )
    .await;
    let started = Instant::now();
    let error = wait_trades(&server.client(), Duration::from_secs(5))
        .await
        .expect_err("wait succeeded on a repeating page token");
    assert!(
        matches!(error, Error::ResponseContract { .. }),
        "want a response contract error, got {error} after {:?} and {} page reads",
        started.elapsed(),
        server.arrivals().len()
    );
    assert_eq!(server.arrivals().len(), 3);
}

/// splitmix64: every random choice of a schedule comes from its seed.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
}

#[derive(Debug, PartialEq)]
enum Outcome {
    Success,
    Cycle,
    Timeout,
}

struct Schedule {
    cum: i64,
    timeout: Duration,
    polls: Vec<Vec<Page>>,
    outcome: Outcome,
    want_trades: Vec<i64>,
    want_complete: bool,
}

fn random_schedule(seed: u64) -> Schedule {
    let mut r = Rng(seed);
    let mut s = Schedule {
        cum: 100,
        timeout: Duration::from_millis(30 + r.below(270)),
        polls: Vec::new(),
        outcome: Outcome::Timeout,
        want_trades: Vec::new(),
        want_complete: false,
    };
    let n_polls = 1 + r.below(3) as usize;
    for p in 0..n_polls {
        let n_pages = 1 + r.below(5) as usize;
        let adds = p == n_polls - 1 && r.below(5) != 0;
        let mut remaining = s.cum;
        let mut pages = Vec::new();
        for i in 0..n_pages {
            let mut page = Page {
                next: if i < n_pages - 1 {
                    format!("t{}", i + 1)
                } else {
                    String::new()
                },
                complete: r.below(3) != 0,
                ..Default::default()
            };
            page.delay = Duration::from_millis(if r.below(3) == 0 {
                r.below(60)
            } else {
                r.below(4)
            });
            for _ in 0..r.below(3) {
                if remaining <= 1 {
                    break;
                }
                let qty = 1 + r.below(remaining as u64 - 1) as i64;
                page.trades.push(qty);
                remaining -= qty;
            }
            pages.push(page);
        }
        if adds && remaining > 0 {
            pages.last_mut().unwrap().trades.push(remaining);
        }
        match r.below(8) {
            0 => {
                let i = r.below(n_pages as u64) as usize;
                pages[i].hang = true;
            }
            1 if n_pages > 1 => {
                pages[n_pages - 1].next = format!("t{}", 1 + r.below(n_pages as u64 - 1));
            }
            _ => {}
        }
        s.polls.push(pages);
    }
    for pages in &s.polls {
        let mut trades = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut token = String::new();
        let outcome = loop {
            let index: usize = if token.is_empty() {
                0
            } else {
                token.trim_start_matches('t').parse().unwrap()
            };
            let page = &pages[index];
            if page.hang {
                break Some(Outcome::Timeout);
            }
            trades.extend(page.trades.iter().copied());
            if page.next.is_empty() {
                if trades.iter().sum::<i64>() == s.cum {
                    s.want_trades = trades.clone();
                    s.want_complete = page.complete;
                    break Some(Outcome::Success);
                }
                break None;
            }
            if !seen.insert(page.next.clone()) {
                break Some(Outcome::Cycle);
            }
            token = page.next.clone();
        };
        if let Some(outcome) = outcome {
            s.outcome = outcome;
            return s;
        }
    }
    s
}

/// Runs one schedule on the paused clock. No page delay or stall that ends
/// past the wait's deadline fires before it, so a wait that honours its
/// deadline returns no later than it and starts no page read after it,
/// however slow the runner. The 4 s guard stops a wait that ignores its
/// deadline before the 5 s HTTP timeout could end a page read for it.
async fn run_schedule(seed: u64) {
    let s = random_schedule(seed);
    let replay = format!(
        "WAIT_SEED={seed} (timeout {:?}, {} polls, outcome {:?})",
        s.timeout,
        s.polls.len(),
        s.outcome
    );
    let server = TradesServer::spawn(s.cum, s.polls.clone()).await;
    let client = server.client();
    let started = Instant::now();
    let deadline = started + s.timeout;
    let result =
        tokio::time::timeout(Duration::from_secs(4), wait_trades(&client, s.timeout)).await;
    let elapsed = started.elapsed();
    let result = result.unwrap_or_else(|_| panic!("{replay}: wait still running after 4 s"));
    assert!(
        elapsed <= s.timeout,
        "{replay}: wait returned after {elapsed:?}"
    );
    for (i, at) in server.arrivals().iter().enumerate() {
        assert!(
            *at <= deadline,
            "{replay}: page read {i} started {:?} after the deadline",
            at.duration_since(deadline)
        );
    }
    match result {
        Ok(result) => {
            assert_eq!(s.outcome, Outcome::Success, "{replay}: wait succeeded");
            assert_eq!(trade_qtys(&result), s.want_trades, "{replay}: trades");
            assert_eq!(
                result.executions_complete, s.want_complete,
                "{replay}: executions_complete"
            );
        }
        Err(Error::ResponseContract { .. }) => {
            assert_eq!(
                s.outcome,
                Outcome::Cycle,
                "{replay}: unexpected contract error"
            );
        }
        Err(error) if is_wait_timeout(&error) => {
            assert!(
                s.outcome == Outcome::Timeout || elapsed >= s.timeout,
                "{replay}: timed out after {elapsed:?}, before the deadline"
            );
        }
        Err(error) => panic!("{replay}: unexpected error {error}"),
    }
}

/// Random schedules vary the polls before trades add up (1-3), pages per poll
/// (1-5), trades per page (0-3), per-page delays (0-60 ms), the wait timeout
/// (30-300 ms), each terminal page's executions_complete, a page that never
/// answers and a repeated next_page_token. Whatever the schedule, the wait
/// returns within its timeout and starts no page after its deadline; a
/// success is the schedule's, with that read's trades and terminal
/// executions_complete; a repeated token is a contract error; anything else is
/// a timeout once the deadline passed.
///
/// WAIT_SEEDS sets the seed count (default 64); WAIT_SEED replays one seed.
/// Sixteen schedules run at a time, each on a paused clock of its own (see
/// [`run_schedule`] and [`paused_runtime`]).
#[test]
fn l2_wait_random_schedules() {
    let seeds: Vec<u64> = match std::env::var("WAIT_SEED") {
        Ok(seed) => vec![seed.parse().expect("WAIT_SEED")],
        Err(_) => (0..std::env::var("WAIT_SEEDS")
            .map(|count| count.parse().expect("WAIT_SEEDS"))
            .unwrap_or(64))
            .collect(),
    };
    for batch in seeds.chunks(16) {
        std::thread::scope(|scope| {
            let runs: Vec<_> = batch
                .iter()
                .map(|&seed| scope.spawn(move || paused_runtime().block_on(run_schedule(seed))))
                .collect();
            for run in runs {
                if let Err(panic) = run.join() {
                    std::panic::resume_unwind(panic);
                }
            }
        });
    }
}

/// A runtime whose clock starts paused, for one schedule. The client's HTTP
/// timeout is a Tokio timer set from the real clock, which a paused clock
/// runs ahead of by the time its own timers skip: at most a schedule's
/// 300 ms here. A clock shared by every schedule would run seconds ahead and
/// put each later page read past its HTTP timeout as it starts.
fn paused_runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .start_paused(true)
        .build()
        .expect("runtime")
}
