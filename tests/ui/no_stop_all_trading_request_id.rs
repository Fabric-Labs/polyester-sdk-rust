// stop_all_trading takes no request id: a reused cancel-all request id
// replays the first cancel-all, which covers no order admitted since, so a
// retried kill switch would leave the orders placed since working. Every
// call cancels fresh.
use polyester::models::StopAllTradingScope;

fn main() {
    let _scope = StopAllTradingScope {
        request_id: Some("stop-1".into()),
        ..Default::default()
    };
}
