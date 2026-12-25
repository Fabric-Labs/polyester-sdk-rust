//! Thin service shells that expose generated Connect clients for full surface parity.

use super::ServiceContext;
use crate::models::SubAccountScope;

macro_rules! thin_service {
    ($name:ident, $client:ty) => {
        #[derive(Clone)]
        pub struct $name {
            pub(crate) ctx: ServiceContext,
        }
        impl $name {
            pub fn new(ctx: ServiceContext) -> Self {
                Self { ctx }
            }
            pub(crate) fn connect_client(&self) -> $client {
                <$client>::new(
                    self.ctx.factory.transport(),
                    self.ctx.factory.connect_config(),
                )
            }
        }
    };
}

#[cfg(feature = "analytics")]
thin_service!(
    ChainAnalyticsService,
    crate::connect::chain::analytics::v1::ChainAnalyticsServiceClient<
        crate::transport::SharedTransport,
    >
);
#[cfg(feature = "lifecycle")]
thin_service!(
    LifecycleService,
    crate::connect::chain::lifecycle::v1::LifecycleReadServiceClient<
        crate::transport::SharedTransport,
    >
);
#[cfg(feature = "marketdata")]
thin_service!(
    HeatmapService,
    crate::connect::marketdata::v1::HeatmapServiceClient<crate::transport::SharedTransport>
);
thin_service!(
    SubAccountsService,
    crate::connect::auth::v1::SubaccountServiceClient<crate::transport::SharedTransport>
);
thin_service!(
    AddressBookService,
    crate::connect::auth::v1::AddressBookServiceClient<crate::transport::SharedTransport>
);
thin_service!(
    SocialVerificationService,
    crate::connect::auth::v1::SocialVerificationServiceClient<crate::transport::SharedTransport>
);
#[cfg(feature = "guard")]
thin_service!(
    GuardSignerService,
    crate::connect::chain::guard::v1::GuardSignerServiceClient<crate::transport::SharedTransport>
);
#[cfg(feature = "transfers")]
thin_service!(
    InternalTransfersService,
    crate::connect::transfer::v1::InternalTransferServiceClient<crate::transport::SharedTransport>
);
#[cfg(feature = "ledger-reads")]
thin_service!(
    TransfersService,
    crate::connect::ledger::read::v1::LedgerReadServiceClient<crate::transport::SharedTransport>
);
#[cfg(feature = "vip")]
thin_service!(
    VipService,
    crate::connect::vip::v1::VipServiceClient<crate::transport::SharedTransport>
);
#[cfg(feature = "fees")]
thin_service!(
    FeeService,
    crate::connect::fees::v1::FeeServiceClient<crate::transport::SharedTransport>
);
thin_service!(
    RateLimitService,
    crate::connect::ratelimit::v1::RateLimitServiceClient<crate::transport::SharedTransport>
);

#[cfg(feature = "marketdata")]
#[cfg_attr(docsrs, doc(cfg(feature = "marketdata")))]
/// Pagination and time bounds for historical heatmap reads.
#[derive(Debug, Clone, Default)]
pub struct GetHeatmapOptions {
    /// Repeat the original range when explicitly supplying bounds on a continuation.
    pub time_range: Option<crate::proto::marketdata::v1::HeatmapTimeRange>,
    /// Opaque token from the previous response; reuse the same request filters.
    pub page_token: Option<String>,
}

#[cfg(feature = "marketdata")]
impl HeatmapService {
    /// Historical orderbook heatmap (Go `HeatmapService.Get` → `ApiData`).
    ///
    /// `interval` is `1s`, `1m`, `5m` or `1h` (or `INTERVAL_1M`), `quantity_mode`
    /// is `close` or `peak`. `depth` is requested as itself when it is a supported
    /// depth (1, 5, 10, 20, 50, 100, 200, 500, 1000), else as the smallest supported
    /// depth covering it, and 0 as 50; the response's `depth` names the depth
    /// requested, and a reply that names another tier, or none, is refused
    /// with [`crate::Error::ResponseContract`]. A depth above 1000 is a
    /// validation error before any request.
    ///
    /// The chain is a replay of the top-N view the depth selects: the base
    /// keyframe holds the top N levels per side, and each bucket's deltas,
    /// applied oldest first, set every listed price's quantity. A quantity of
    /// 0 deletes the level: it was removed from the book or left the top N. A
    /// level that enters the top N is listed even when the bucket did not
    /// change it, and changes deeper than N are omitted, so the replay needs
    /// no clipping and gives the same book after each bucket at every page
    /// limit. In `peak` mode the base keyframe is only the replay's starting
    /// point: do not render it as a bucket. The newest buckets can be read
    /// again with more updates and a higher `book_seq_end`.
    ///
    /// `limit` is the most buckets one page returns, 1 to 20000, and at most
    /// 5000 at the one-second interval. A limit outside that is a validation
    /// error before any request; follow the page token for more.
    pub async fn get(
        &self,
        symbol: &str,
        interval: &str,
        depth: u32,
        limit: u32,
        quantity_mode: &str,
    ) -> crate::errors::Result<crate::models::ApiData> {
        self.get_with_options(
            symbol,
            interval,
            depth,
            limit,
            quantity_mode,
            GetHeatmapOptions::default(),
        )
        .await
    }

    /// Read a heatmap page with explicit time bounds or an opaque continuation token.
    /// A token without a supplied range omits the default time window.
    pub async fn get_with_options(
        &self,
        symbol: &str,
        interval: &str,
        depth: u32,
        limit: u32,
        quantity_mode: &str,
        opts: GetHeatmapOptions,
    ) -> crate::errors::Result<crate::models::ApiData> {
        use crate::codecs::decode::api_data_from_proto;
        use crate::codecs::heatmap::{
            heatmap_depth_for_levels, resolve_heatmap_interval, resolve_heatmap_quantity_mode,
        };
        use crate::errors::Error;
        use crate::proto::marketdata::v1::{
            GetOrderbookHeatmapRequest, HeatmapInterval, HeatmapTimeRange,
        };
        use buffa::Enumeration as _;
        use buffa_types::google::protobuf::Timestamp;
        use std::time::{SystemTime, UNIX_EPOCH};

        super::limits::check_limit_range(
            "heatmap.get",
            limit,
            super::limits::HEATMAP_LIMIT_MIN,
            super::limits::HEATMAP_LIMIT_MAX,
        )?;
        let interval_enum = resolve_heatmap_interval(interval)?;
        if interval_enum == HeatmapInterval::Interval1s {
            super::limits::check_limit_range(
                "heatmap.get",
                limit,
                super::limits::HEATMAP_LIMIT_MIN,
                super::limits::HEATMAP_LIMIT_1S_MAX,
            )?;
        }
        self.ctx.wait_for_catalogs().await?;
        let symbol_id = self
            .ctx
            .catalogs
            .symbol_id_for_symbol(symbol)
            .ok_or_else(|| {
                Error::validation(format!(
                    "unknown symbol {symbol}; call hydrate_catalogs / get_spot_config first"
                ))
            })?;
        let depth_enum = heatmap_depth_for_levels(depth)?;
        let qty_mode = resolve_heatmap_quantity_mode(quantity_mode)?;
        let page_token = opts.page_token.unwrap_or_default();
        let time_range = opts.time_range.or_else(|| {
            if !page_token.is_empty() {
                return None;
            }
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default();
            let end = Timestamp {
                seconds: now.as_secs() as i64,
                nanos: now.subsec_nanos() as i32,
                ..Default::default()
            };
            let start = Timestamp {
                seconds: end.seconds.saturating_sub(300),
                nanos: end.nanos,
                ..Default::default()
            };
            Some(HeatmapTimeRange {
                start_time: start.into(),
                end_time: end.into(),
                ..Default::default()
            })
        });
        let req = GetOrderbookHeatmapRequest {
            symbol_id,
            interval: interval_enum.into(),
            depth: depth_enum.into(),
            time_range: time_range.map_or_else(Default::default, Into::into),
            page_token,
            limit: if limit == 0 { 100 } else { limit },
            quantity_mode: qty_mode.into(),
            ..Default::default()
        };
        let client = self.connect_client();
        let resp = super::unary::await_public(client.get_orderbook_heatmap(req))
            .await?
            .into_owned();
        // The reply names the depth it was read at: the tier asked for. No
        // tier, an unknown one, 5000 (which the heatmap refuses) or another
        // tier breaks the contract.
        if resp.depth.as_known() != Some(depth_enum) {
            return Err(Error::response_contract(
                "GetOrderbookHeatmap",
                format!(
                    "served depth tier {} for a request at {}",
                    crate::codecs::decode::enum_proto_name(&resp.depth),
                    depth_enum.proto_name()
                ),
            ));
        }
        Ok(api_data_from_proto(&resp))
    }

    /// Subscribe to live heatmap buckets (requires hydrated catalogs)
    /// on the channel the server publishes `interval` on (`1s`, `1m`, `5m` or `1h`,
    /// or `INTERVAL_1S`). Any other interval is a validation error before connecting.
    ///
    /// Key buckets by `ts_sec`. Replace a stored bucket with one of a higher
    /// `book_seq_end`, final or not, and at an equal `book_seq_end` with a
    /// final one (`is_final`) over a provisional one; never replace a bucket
    /// with a lower `book_seq_end`. A bucket's final can arrive after an
    /// update for a newer bucket, so keep every `ts_sec`, not only the latest.
    /// A final bucket can be published again with later updates and a higher
    /// `book_seq_end`, and the same final payload can arrive more than once.
    /// Updates of a bucket still open are best effort.
    pub async fn subscribe_live(
        &self,
        symbol: &str,
        interval: &str,
    ) -> crate::errors::Result<crate::realtime::TypedSubscription<crate::models::ApiData>> {
        use crate::codecs::heatmap::heatmap_interval_channel_name;
        use crate::errors::Error;
        self.ctx.wait_for_catalogs().await?;
        let symbol_id = self
            .ctx
            .catalogs
            .symbol_id_for_symbol(symbol)
            .ok_or_else(|| {
                Error::validation(format!(
                    "unknown symbol {symbol}; call hydrate_catalogs / get_spot_config first"
                ))
            })?;
        let interval_name = heatmap_interval_channel_name(interval)?;
        let channel = format!("public:spot:market:heatmap:{interval_name}:{symbol_id}:proto");
        self.ctx
            .realtime
            .subscribe_proto(
                &channel,
                crate::codecs::decode::heatmap_live_bucket_from_bytes,
            )
            .await
    }
}

#[cfg(feature = "transfers")]
/// A transfer's amount, exact at 18 decimals; one that fits and is not
/// positive is refused with `not_positive` of the message.
fn internal_transfer_amount_e18(
    quantity: &crate::types::AssetAmount,
    quantity_scale: Option<u32>,
    asset_id: u32,
    not_positive: impl FnOnce(&'static str) -> crate::errors::Error,
) -> crate::errors::Result<crate::proto::polyester::r#type::v1::U128> {
    use crate::codecs::scalars::{LEDGER_SCALE, i128_to_u128};
    use crate::types::{QuantityDomain, resolve_positive_asset_amount};

    let scaled = resolve_positive_asset_amount(
        quantity,
        quantity_scale,
        LEDGER_SCALE,
        QuantityDomain::LedgerE18,
        Some(asset_id),
        not_positive,
    )?;
    i128_to_u128(scaled)
}

#[cfg(feature = "transfers")]
/// The operation a batch leg's refusal names.
const BATCH_CREATE_OP: &str = "batch_create_internal_transfers";

#[cfg(feature = "transfers")]
/// The most characters the contract takes in a transfer's or batch leg's
/// `destination_smart_account_address`.
const SMART_ACCOUNT_ADDRESS_MAX_LEN: usize = 128;

#[cfg(feature = "transfers")]
/// The refusal of an abandon's idempotency key, as the API refuses it,
/// `ERROR_CODE_INVALID_REQUEST`: by its schema when it breaks the contract's
/// length bounds (`idempotency_key` / `string.min_len` or `string.max_len`),
/// then after them when it holds NUL, then by its handler when it is only
/// spaces, naming no field.
fn abandon_key_refusal(idempotency_key: &str) -> crate::errors::Result<()> {
    const OP: &str = "abandon_internal_transfer_batch";
    if let Some((message, rule, detail)) = length_refusal(
        OP,
        "idempotency_key",
        idempotency_key,
        super::limits::IDEMPOTENCY_KEY_MAX_LEN,
    ) {
        return Err(transfer_schema_refusal(
            message,
            "idempotency_key",
            rule,
            detail,
        ));
    }
    if let Some(err) = super::violation_text::nul_refusal(
        crate::errors::transfer_codes::INVALID_REQUEST,
        "idempotency_key",
        idempotency_key,
    ) {
        return Err(err);
    }
    if idempotency_key.trim().is_empty() {
        return Err(crate::errors::Error::code_refusal(
            crate::errors::transfer_codes::INVALID_REQUEST,
            format!("{OP} idempotency_key must not be blank"),
        ));
    }
    Ok(())
}

#[cfg(feature = "transfers")]
/// The fields of a transfer, or of a batch leg, as the API reads them.
struct TransferLeg<'a> {
    asset_id: u32,
    quantity: &'a crate::types::AssetAmount,
    quantity_scale: Option<u32>,
    subaccount_id: SubAccountScope,
    destination_account_id: Option<&'a str>,
    destination_subaccount_id: Option<&'a str>,
    destination_smart_account_address: Option<&'a str>,
}

#[cfg(feature = "transfers")]
impl<'a> TransferLeg<'a> {
    fn of_leg(leg: &'a crate::models::InternalTransferBatchLeg) -> Self {
        Self {
            asset_id: leg.asset_id,
            quantity: &leg.quantity,
            quantity_scale: leg.quantity_scale,
            subaccount_id: leg.subaccount_id,
            destination_account_id: leg.destination_account_id.as_deref(),
            destination_subaccount_id: leg.destination_subaccount_id.as_deref(),
            destination_smart_account_address: leg.destination_smart_account_address.as_deref(),
        }
    }
}

#[cfg(feature = "transfers")]
/// A transfer's or batch leg's destination, as sent.
enum TransferDestination {
    Account(u64),
    Subaccount(u64),
    Address(String),
}

#[cfg(feature = "transfers")]
/// A transfer or batch leg read for the wire. A field is `None` when its
/// mistake is held.
struct TransferLegWire {
    subaccount_id: u64,
    amount_e18: Option<crate::proto::polyester::r#type::v1::U128>,
    destination: Option<TransferDestination>,
}

#[cfg(feature = "transfers")]
/// Where the internal transfer API refuses each mistake of a transfer
/// (`leg` is `None`) or of a batch's leg `leg`. Its request schema checks a
/// transfer's or leg's destination oneof, then its fields in declaration
/// order (the destination IDs, `asset_id`, `amount_e18`,
/// `idempotency_key`); a batch's legs, leg by leg, come before its key. Its
/// handler then checks a transfer's sub-account, its key's blank spelling,
/// its amount and its destination ID; a batch's blank key, its number of
/// legs, every leg's sub-account, then each leg's amount and destination
/// ID.
mod transfer_place {
    use super::super::held_rule::{Place, Stage};

    /// The oneof (0) or field numbered `field` of a transfer or leg.
    pub(super) const fn field(leg: Option<usize>, field: usize) -> Place {
        match leg {
            None => (Stage::Schema, (0, 0, field)),
            Some(leg) => (Stage::Schema, (1, leg, field)),
        }
    }
    /// A batch's `legs` (field 1) when there are none.
    pub(super) const LEGS: Place = (Stage::Schema, (1, 0, 0));
    /// A batch's `idempotency_key` (field 2).
    pub(super) const BATCH_KEY: Place = (Stage::Schema, (2, 0, 0));
    /// A transfer's blank key.
    pub(super) const BLANK_KEY: Place = (Stage::Handler, (1, 0, 0));
    /// A batch's blank key.
    pub(super) const BATCH_BLANK_KEY: Place = (Stage::Handler, (0, 0, 0));
    /// A batch of more legs than the API takes.
    pub(super) const TOO_MANY_LEGS: Place = (Stage::Handler, (1, 0, 0));
    pub(super) const fn sub_account(leg: Option<usize>) -> Place {
        match leg {
            None => (Stage::Handler, (0, 0, 0)),
            Some(leg) => (Stage::Handler, (2, leg, 0)),
        }
    }
    pub(super) const fn amount(leg: Option<usize>) -> Place {
        match leg {
            None => (Stage::Handler, (2, 0, 0)),
            Some(leg) => (Stage::Handler, (3, leg, 0)),
        }
    }
    pub(super) const fn destination_id(leg: Option<usize>) -> Place {
        match leg {
            None => (Stage::Handler, (3, 0, 0)),
            Some(leg) => (Stage::Handler, (3, leg, 1)),
        }
    }
}

#[cfg(feature = "transfers")]
/// A mistake the internal transfer API's request schema refuses:
/// `ERROR_CODE_INVALID_REQUEST` with the field's violation.
/// The violation carries `detail`, the API's text for the rule.
fn transfer_schema_refusal(
    message: impl Into<String>,
    path: impl Into<String>,
    rule_id: &str,
    detail: impl Into<String>,
) -> crate::errors::Error {
    super::violation_text::refusal(
        crate::errors::transfer_codes::INVALID_REQUEST,
        path,
        rule_id,
        message,
        detail,
    )
}

#[cfg(feature = "transfers")]
/// The API's text for an internal transfer batch read naming neither of its
/// keys: the request's `message.oneof` rule over `request_id` and
/// `idempotency_key`.
fn batch_key_oneof() -> String {
    super::violation_text::message_oneof(&["request_id", "idempotency_key"])
}

#[cfg(feature = "transfers")]
/// `err`, a refusal of the batch leg `leg` that does not name it, with its
/// message naming it; any other error as it is.
fn at_leg(leg: Option<usize>, err: crate::errors::Error) -> crate::errors::Error {
    use crate::errors::Error;
    let Some(leg) = leg else {
        return err;
    };
    let named = |message: String| format!("{BATCH_CREATE_OP} legs[{leg}]: {message}");
    match err {
        Error::Validation(message) => Error::Validation(named(message)),
        Error::Api {
            message,
            code,
            metadata,
            violations,
            answer: None,
        } => Error::Api {
            message: named(message),
            code,
            metadata,
            violations,
            answer: None,
        },
        other => other,
    }
}

#[cfg(feature = "transfers")]
/// The refusal an idempotency key or request ID gets for breaking the
/// contract's length bounds, `operation`'s [`super::limits::check_len`]
/// message with the rule it breaks: `string.min_len` when empty,
/// `string.max_len` when over `max` characters.
fn length_refusal(
    operation: &str,
    field: &str,
    value: &str,
    max: usize,
) -> Option<(String, &'static str, String)> {
    let err = super::limits::check_len(operation, field, value, max).err()?;
    let message = match err {
        crate::errors::Error::Validation(message) => message,
        other => other.to_string(),
    };
    Some(if value.is_empty() {
        ("string.min_len", super::violation_text::min_len(1))
    } else {
        ("string.max_len", super::violation_text::max_len(max))
    })
    .map(|(rule, detail)| (message, rule, detail))
}

#[cfg(feature = "transfers")]
/// Read `leg`, the transfer (`at` is `None`) or the batch leg `at`, for the
/// wire, holding each of its mistakes in `held` where the API refuses it:
/// - no destination, `destination` / `required`; a destination ID of 0,
///   `destination_account_id` or `destination_subaccount_id` /
///   `fixed64.gt`; an address alone that is empty or over 128 characters,
///   `destination_smart_account_address` / `string.min_len` or
///   `string.max_len`; an `asset_id` of 0, `asset_id` / `uint32.gt`
///   (`ERROR_CODE_INVALID_REQUEST`, under `legs[i].` in a batch);
/// - two destinations, or an amount that cannot be put on the wire, with no
///   code, where the oneof or the field ranks;
/// - a sub-account of 0, with no code, or a configured default that is no
///   public ID, `ERROR_CODE_INVALID_SUBACCOUNT_ID`; an amount of 0,
///   `ERROR_CODE_INVALID_AMOUNT`; a destination ID that is no public ID, or
///   an address alone of only spaces, `ERROR_CODE_INVALID_DESTINATION`: the
///   handler's, naming no field.
fn read_transfer_leg(
    ctx: &ServiceContext,
    leg: TransferLeg<'_>,
    at: Option<usize>,
    held: &mut super::held_rule::HeldRule,
) -> TransferLegWire {
    use crate::codecs::scalars::parse_account_id_or;
    use crate::errors::{Error, transfer_codes};
    let path = |field: &str| match at {
        None => field.to_owned(),
        Some(i) => format!("legs[{i}].{field}"),
    };
    let subaccount_id = super::scope::resolve_handler_subaccount(
        ctx,
        leg.subaccount_id,
        transfer_codes::INVALID_SUBACCOUNT_ID,
    )
    .unwrap_or_else(|err| {
        held.hold_at(transfer_place::sub_account(at), at_leg(at, err));
        0
    });
    // A supplied account or sub-account ID is that destination, even an
    // empty or blank one, which is then refused as no ID. A blank or empty
    // address beside one is dropped; alone it is the destination, and
    // refused as the API refuses it.
    let has_id = leg.destination_account_id.is_some() || leg.destination_subaccount_id.is_some();
    let address = leg
        .destination_smart_account_address
        .filter(|address| !has_id || !address.trim().is_empty());
    let leg_message = |message: &str| match at {
        None => message.to_owned(),
        Some(i) => format!("{BATCH_CREATE_OP} legs[{i}]: {message}"),
    };
    let given = [
        leg.destination_account_id.is_some(),
        leg.destination_subaccount_id.is_some(),
        address.is_some(),
    ];
    let one_destination = match at {
        None => "create requires exactly one of destination_account_id, destination_subaccount_id, or destination_smart_account_address".to_owned(),
        Some(i) => format!(
            "{BATCH_CREATE_OP} legs[{i}] requires exactly one of destination_account_id, destination_subaccount_id, or destination_smart_account_address"
        ),
    };
    let mut destination_id = |raw: &str, field: &str, number: usize| {
        let mut zero = false;
        parse_account_id_or(raw, field, |message| {
            zero = true;
            Error::validation(message)
        })
        .map_err(|err| match err {
            Error::Validation(message) if zero => {
                let message = match at {
                    None => message,
                    Some(i) => format!("{BATCH_CREATE_OP} legs[{i}]: {message}"),
                };
                held.hold_at(
                    transfer_place::field(at, number),
                    transfer_schema_refusal(
                        message,
                        path(field),
                        "fixed64.gt",
                        super::violation_text::greater_than(0),
                    ),
                );
            }
            Error::Validation(message) => held.hold_at(
                transfer_place::destination_id(at),
                at_leg(
                    at,
                    Error::code_refusal(transfer_codes::INVALID_DESTINATION, message),
                ),
            ),
            other => held.hold_at(transfer_place::destination_id(at), at_leg(at, other)),
        })
        .ok()
    };
    let destination = match given.iter().filter(|given| **given).count() {
        0 => {
            held.hold_at(
                transfer_place::field(at, 0),
                transfer_schema_refusal(
                    one_destination,
                    path("destination"),
                    "required",
                    super::violation_text::ONEOF_REQUIRED,
                ),
            );
            None
        }
        1 => match (
            leg.destination_account_id,
            leg.destination_subaccount_id,
            address,
        ) {
            (Some(raw), _, _) => {
                destination_id(raw, "destination_account_id", 2).map(TransferDestination::Account)
            }
            (_, Some(raw), _) => destination_id(raw, "destination_subaccount_id", 3)
                .map(TransferDestination::Subaccount),
            (_, _, Some(address)) => {
                let schema = |rule: &str, message: String| {
                    let detail = if rule == "string.min_len" {
                        super::violation_text::min_len(1)
                    } else {
                        super::violation_text::max_len(SMART_ACCOUNT_ADDRESS_MAX_LEN)
                    };
                    transfer_schema_refusal(
                        leg_message(&message),
                        path("destination_smart_account_address"),
                        rule,
                        detail,
                    )
                };
                let len = address.chars().count();
                if address.is_empty() {
                    held.hold_at(
                        transfer_place::field(at, 4),
                        schema(
                            "string.min_len",
                            "destination_smart_account_address is required".to_owned(),
                        ),
                    );
                    None
                } else if len > SMART_ACCOUNT_ADDRESS_MAX_LEN {
                    held.hold_at(
                        transfer_place::field(at, 4),
                        schema(
                            "string.max_len",
                            format!(
                                "destination_smart_account_address is {len} characters; at most {SMART_ACCOUNT_ADDRESS_MAX_LEN} are allowed"
                            ),
                        ),
                    );
                    None
                } else if address.trim().is_empty() {
                    // The schema takes it; the API's handler trims it to
                    // none.
                    held.hold_at(
                        transfer_place::destination_id(at),
                        Error::code_refusal(
                            transfer_codes::INVALID_DESTINATION,
                            leg_message(
                                "destination_smart_account_address is not a valid smart account address",
                            ),
                        ),
                    );
                    None
                } else {
                    Some(TransferDestination::Address(address.to_owned()))
                }
            }
            (None, None, None) => None,
        },
        // Two destinations cannot be put on the wire.
        _ => {
            held.hold_at(
                transfer_place::field(at, 0),
                Error::validation(one_destination),
            );
            None
        }
    };
    if leg.asset_id == 0 {
        let message = match at {
            None => "asset_id is required".to_owned(),
            Some(i) => format!("{BATCH_CREATE_OP} legs[{i}].asset_id is required"),
        };
        held.hold_at(
            transfer_place::field(at, 5),
            transfer_schema_refusal(
                message,
                path("asset_id"),
                "uint32.gt",
                super::violation_text::greater_than(0),
            ),
        );
    }
    let mut not_positive = false;
    let amount_e18 =
        internal_transfer_amount_e18(leg.quantity, leg.quantity_scale, leg.asset_id, |message| {
            not_positive = true;
            Error::code_refusal(transfer_codes::INVALID_AMOUNT, message)
        })
        .map_err(|err| {
            let place = if not_positive {
                transfer_place::amount(at)
            } else {
                transfer_place::field(at, 6)
            };
            held.hold_at(place, at_leg(at, err));
        })
        .ok();
    TransferLegWire {
        subaccount_id,
        amount_e18,
        destination,
    }
}

#[cfg(feature = "transfers")]
impl InternalTransfersService {
    /// Create an internal transfer. Quantity must be an [`crate::types::AssetAmount`].
    ///
    /// A transfer the API would refuse is refused before sending as it
    /// answers the first mistake it meets, an [`crate::errors::Error::Api`]
    /// with no answer. Its schema first, `ERROR_CODE_INVALID_REQUEST` with
    /// the field's violation: no destination (`destination` / `required`), a
    /// destination ID of 0 (`destination_account_id` or
    /// `destination_subaccount_id` / `fixed64.gt`), a smart account address,
    /// the only destination, that is empty or over 128 characters
    /// (`destination_smart_account_address` / `string.min_len` or
    /// `string.max_len`), an `asset_id` of 0 (`asset_id` / `uint32.gt`), an
    /// idempotency key that is empty or over
    /// 128 characters (`idempotency_key` / `string.min_len` or
    /// `string.max_len`). Then its handler, naming no field: a configured
    /// default sub-account that is no public ID
    /// (`ERROR_CODE_INVALID_SUBACCOUNT_ID`), a blank key
    /// (`ERROR_CODE_INVALID_REQUEST`), an amount of 0
    /// (`ERROR_CODE_INVALID_AMOUNT`) and a destination ID that is no public
    /// ID or a lone address of only spaces
    /// (`ERROR_CODE_INVALID_DESTINATION`). A blank or empty address beside a
    /// destination ID is dropped. Two destinations, an amount
    /// that cannot be put on the wire and a sub-account of 0 are refused
    /// with [`crate::errors::Error::Validation`], where their field ranks.
    ///
    /// A retry with the same idempotency key and values is answered by the
    /// transfer that key holds. While
    /// [`crate::errors::Error::mutation_outcome_unknown`] is true of the error,
    /// send the same request again with the same key, never a new one. When
    /// [`crate::errors::Error::is_idempotency_key_abandoned`] is true nothing
    /// moved under the key and nothing ever will: send the transfer again under
    /// a new key.
    ///
    /// If a resend with the same key answers `ERROR_CODE_INSUFFICIENT_FUNDS`
    /// while an earlier attempt may still be running, treat the outcome as
    /// unknown: send the same key again or read the transfer, do not switch to
    /// a new key.
    pub async fn create(
        &self,
        params: crate::models::CreateInternalTransferParams,
    ) -> crate::errors::Result<crate::models::InternalTransferResult> {
        use super::held_rule::HeldRule;
        use super::limits::IDEMPOTENCY_KEY_MAX_LEN;
        use super::unary;
        use crate::codecs::decode::internal_transfer_from_proto;
        use crate::errors::{Error, transfer_codes};
        use crate::proto::transfer::v1::{
            CreateInternalTransferRequest, create_internal_transfer_request::Destination,
        };
        const KEY: &str = "create requires a non-empty idempotency_key reused across retries";

        let mut held = HeldRule::default();
        let wire = read_transfer_leg(
            &self.ctx,
            TransferLeg {
                asset_id: params.asset_id,
                quantity: &params.quantity,
                quantity_scale: params.quantity_scale,
                subaccount_id: params.subaccount_id,
                destination_account_id: params.destination_account_id.as_deref(),
                destination_subaccount_id: params.destination_subaccount_id.as_deref(),
                destination_smart_account_address: params
                    .destination_smart_account_address
                    .as_deref(),
            },
            None,
            &mut held,
        );
        let key = &params.idempotency_key;
        if key.is_empty() {
            held.hold_at(
                transfer_place::field(None, 7),
                transfer_schema_refusal(
                    KEY,
                    "idempotency_key",
                    "string.min_len",
                    super::violation_text::min_len(1),
                ),
            );
        } else if let Some((message, rule, detail)) = length_refusal(
            "create_internal_transfer",
            "idempotency_key",
            key,
            IDEMPOTENCY_KEY_MAX_LEN,
        ) {
            held.hold_at(
                transfer_place::field(None, 7),
                transfer_schema_refusal(message, "idempotency_key", rule, detail),
            );
        } else if let Some(err) = super::violation_text::nul_refusal(
            transfer_codes::INVALID_REQUEST,
            "idempotency_key",
            key,
        ) {
            held.hold_at(transfer_place::field(None, 7), err);
        } else if key.trim().is_empty() {
            held.hold_at(
                transfer_place::BLANK_KEY,
                Error::code_refusal(transfer_codes::INVALID_REQUEST, KEY),
            );
        }
        if let Some(err) = held.take_refusal() {
            return Err(err);
        }
        // A transfer with no amount or destination was refused above.
        let (Some(amount_e18), Some(destination)) = (wire.amount_e18, wire.destination) else {
            return Err(Error::validation(
                "create requires an amount and a destination",
            ));
        };
        let mut req = CreateInternalTransferRequest {
            asset_id: params.asset_id,
            idempotency_key: params.idempotency_key,
            subaccount_id: wire.subaccount_id,
            ..Default::default()
        };
        *req.amount_e18.get_or_insert_default() = amount_e18;
        req.destination = Some(match destination {
            TransferDestination::Account(id) => Destination::DestinationAccountId(id),
            TransferDestination::Subaccount(id) => Destination::DestinationSubaccountId(id),
            TransferDestination::Address(address) => {
                Destination::DestinationSmartAccountAddress(address)
            }
        });

        let client = self.connect_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/transfer.v1.InternalTransferService/CreateInternalTransfer",
            req,
            |req, opts| client.create_internal_transfer_with_options(req, opts),
        )
        .await?
        .into_owned();
        internal_transfer_from_proto(&resp)
    }

    /// Move 1 to 500 Trading to Trading transfers together, under one
    /// idempotency key and one MFA check (`BatchCreateInternalTransfers`):
    /// every leg is credited, or no leg moves. An API key needs no MFA. Each
    /// leg's amount is rescaled exactly to 18 decimals as for
    /// [`Self::create`].
    ///
    /// The result's `status` is `accepted` (every leg `credited`, with its
    /// `transfer_id` and `flow_id`), `refused` (nothing moved, and nothing
    /// will under this key: the legs that caused it carry `error_code`;
    /// submit again under a new key) or `processing` (the outcome is not
    /// known yet: the batch completes on its own; follow it with
    /// [`Self::get_batch`], or retry with the same key and legs, which
    /// returns its current state).
    ///
    /// The legs may debit at most 10 distinct source accounts (more is
    /// refused with
    /// [`crate::errors::transfer_codes::BATCH_TOO_MANY_SOURCES`]) and at most
    /// 50 distinct source account and asset pairs, and a source, destination
    /// and asset combination may appear only once (both refused by the API
    /// with `INVALID_REQUEST`). A batch counts once against the internal
    /// transfer rate limit, with a weight of `max(ceil(legs / 50), distinct
    /// source accounts)`: size batches to stay within the account's burst
    /// before sending, since one that outweighs it is never admitted. Like
    /// every failure of this call, its `RATE_LIMIT_EXCEEDED` is an unknown
    /// outcome: retry under the same key with the same legs, after
    /// Retry-After when there is one.
    ///
    /// Refused before sending: no legs or more than 500, an idempotency key
    /// that is empty, blank or over 128 characters, a leg without an asset ID
    /// or without exactly one destination, and an amount that is not exact at
    /// 18 decimals. Each is refused as the API answers it: a leg's mistake as
    /// [`Self::create`] refuses it, named under `legs[i]`; no legs, `legs` /
    /// `repeated.min_items`; a key that is empty or too long, after the
    /// legs; then a blank key, more than 500 legs (both
    /// `ERROR_CODE_INVALID_REQUEST`, naming no field), every leg's
    /// sub-account, and each leg's amount and destination ID. A reply that
    /// breaks the contract is an
    /// [`crate::errors::Error::Server`] with an unknown outcome that keeps the
    /// answer's status and Retry-After: the batch may have moved funds, so
    /// retry it with the same key and legs.
    ///
    /// A `refused` batch is final for its key: fix the cause and submit under
    /// a new key. A call that got no answer, its deadline passing before any
    /// included, is an [`crate::errors::Error::Transport`]. Every other
    /// failure of the call, whatever the server answered, is an
    /// [`crate::errors::Error::Server`] with an unknown outcome ([`crate::errors::Error::mutation_outcome_unknown`]) that this
    /// SDK does not retry, keeping the answer's status, Retry-After and code:
    /// send the batch again under the same idempotency key and legs, which is
    /// safe whether or not it was admitted, or give it up with
    /// [`Self::abandon_batch`]. The one exception is a key that was abandoned:
    /// that refusal is an [`crate::errors::Error::Api`] for which
    /// [`crate::errors::Error::is_idempotency_key_abandoned`] is true
    /// (`ERROR_CODE_IDEMPOTENCY_KEY_ABANDONED`). Nothing moved under the key
    /// and it is final, not retryable and not an unknown outcome: submit the
    /// batch under a new key. Answered as a server failure (HTTP 5xx) it is an
    /// unknown outcome like any other.
    pub async fn batch_create(
        &self,
        params: crate::models::BatchCreateInternalTransfersParams,
    ) -> crate::errors::Result<crate::models::InternalTransferBatchResult> {
        use crate::codecs::decode::internal_transfer_batch_from_proto;
        let req = self.encode_batch_create(params)?;
        let requested = req.legs.len();
        let client = self.connect_client();
        const PROCEDURE: &str = "/transfer.v1.InternalTransferService/BatchCreateInternalTransfers";
        let resp = match super::unary::try_auth(&self.ctx.factory, PROCEDURE, req, |req, opts| {
            client.batch_create_internal_transfers_with_options(req, opts)
        })
        .await?
        {
            Ok(resp) => resp,
            Err(err) => return Err(batch_create_failure(err, PROCEDURE)),
        };
        // A decoded reply that breaks the contract is an unknown outcome too,
        // keeping the answer's status and Retry-After.
        let answer = crate::errors::answer_from_headers(200, resp.headers());
        internal_transfer_batch_from_proto(&resp.into_owned(), requested).map_err(|err| {
            crate::errors::Error::Server {
                message: err.to_string(),
                code: None,
                answer: Some(Box::new(answer)),
            }
        })
    }

    /// Read a batch's current outcome and the state of every leg by the
    /// `request_id` [`Self::batch_create`] returned
    /// (`GetInternalTransferBatch`), as the batch was answered: for example
    /// to follow a `processing` batch without resubmitting it. The read
    /// does not submit or retry the batch and needs no fresh MFA.
    ///
    /// An API key whose policy does not grant `READ_INTERNAL_TRANSFERS` is
    /// refused for every request ID, whether the batch exists or not, with
    /// [`crate::errors::Error::PermissionDenied`] whose `code` is
    /// `ERROR_CODE_PERMISSION_DENIED` (ConnectRPC `permission_denied`, HTTP
    /// 403) and whose message names the action to grant: grant it on the
    /// key's policy rather than treating the batch as unknown. It is final,
    /// not retryable. A caller allowed to read transfers must be allowed to
    /// read those of every source account of the batch; any other batch is
    /// not found (`ERROR_CODE_NOT_FOUND`), as an unknown one is.
    ///
    /// `request_id` is sent as given; one that is empty, over 39 characters,
    /// or not decimal digits without a leading zero is refused before
    /// sending. A reply that breaks the contract, or names no batch or
    /// another batch than `request_id`, is an
    /// [`crate::errors::Error::ResponseContract`]: it reads by request ID only,
    /// so the reply must echo it. A batch keeps its request ID once it has
    /// one, even when it is refused later. A batch refused before it received
    /// one, and an abandoned key, never answer this read: read them by key
    /// with [`Self::get_batch_by_key`] (an abandoned key reads `abandoned`,
    /// with no `request_id` and no legs). A source account whose owner cannot
    /// be verified also reads as not found here; by key it answers a
    /// retryable `unavailable`.
    pub async fn get_batch(
        &self,
        request_id: &str,
    ) -> crate::errors::Result<crate::models::InternalTransferBatchResult> {
        use super::limits::BATCH_TRANSFER_REQUEST_ID_MAX_LEN;
        use crate::codecs::decode::internal_transfer_batch_from_get_response;
        use crate::errors::Error;
        use crate::proto::transfer::v1::GetInternalTransferBatchRequest;
        const OP: &str = "get_internal_transfer_batch";
        if let Some((message, rule, detail)) = length_refusal(
            OP,
            "request_id",
            request_id,
            BATCH_TRANSFER_REQUEST_ID_MAX_LEN,
        ) {
            // An empty request ID names neither of the request's keys.
            return Err(if request_id.is_empty() {
                transfer_schema_refusal(message, "", "message.oneof", batch_key_oneof())
            } else {
                transfer_schema_refusal(message, "request_id", rule, detail)
            });
        }
        let bytes = request_id.as_bytes();
        if !(bytes[0] != b'0' && bytes.iter().all(u8::is_ascii_digit)) {
            return Err(transfer_schema_refusal(
                format!(
                    "{OP} request_id {request_id:?} is not a batch request ID: decimal digits without a leading zero"
                ),
                "request_id",
                "string.pattern",
                super::violation_text::pattern(super::violation_text::BATCH_REQUEST_ID_PATTERN),
            ));
        }
        let req = GetInternalTransferBatchRequest {
            request_id: request_id.to_owned(),
            ..Default::default()
        };
        let client = self.connect_client();
        let resp = super::unary::await_auth(
            &self.ctx.factory,
            "/transfer.v1.InternalTransferService/GetInternalTransferBatch",
            req,
            |req, opts| client.get_internal_transfer_batch_with_options(req, opts),
        )
        .await?
        .into_owned();
        let batch = internal_transfer_batch_from_get_response(&resp)?;
        // A read by request ID must answer the batch it asked for.
        if batch.request_id != request_id {
            return Err(Error::response_contract(
                "GetInternalTransferBatch",
                format!(
                    "reply names batch {:?}, not {request_id:?}",
                    batch.request_id
                ),
            ));
        }
        Ok(batch)
    }

    /// Make the absence of a batch under an idempotency key final
    /// (`AbandonInternalTransferBatch`), for example after a
    /// [`Self::batch_create`] whose answer was lost and that may never have
    /// reached the server.
    ///
    /// If a batch was submitted under the key, it answers that batch's
    /// outcome (`accepted`, `processing` or `refused`, as [`Self::get_batch`]
    /// reads it) and changes nothing. If there is none, or the batch still
    /// waits for an MFA proof it needs, it records the key as
    /// abandoned and answers status `abandoned`, with no `request_id` and no
    /// legs: no funds moved under the key and none ever will. Every later
    /// [`Self::batch_create`] under the key, a retry included, is then refused
    /// with an [`crate::errors::Error::Api`] for which
    /// [`crate::errors::Error::is_idempotency_key_abandoned`] is true, and
    /// every later abandon of it answers `abandoned` again. A create and an
    /// abandon that race on one key end in exactly one of the two outcomes.
    ///
    /// The key is scoped as [`Self::batch_create`] scopes it, to the API key.
    /// The key's policy must grant `INTERNAL_TRANSFER`, and to answer an
    /// existing batch also the read permission on every source account of
    /// the batch, refused as [`Self::get_batch`] refuses it. It needs no MFA,
    /// as it never moves funds, and counts as one batch create against the
    /// rate limit. Calling it again with the same key is always safe: an
    /// error whose outcome is unknown
    /// ([`crate::errors::Error::mutation_outcome_unknown`], such as a server
    /// failure or a timeout) is resolved by calling it again with the same
    /// key.
    ///
    /// An idempotency key that is empty or over 128 characters, or only
    /// spaces, is refused before sending as the API refuses it,
    /// `ERROR_CODE_INVALID_REQUEST`. A reply that breaks the contract is an
    /// [`crate::errors::Error::ResponseContract`].
    pub async fn abandon_batch(
        &self,
        idempotency_key: &str,
    ) -> crate::errors::Result<crate::models::InternalTransferBatchResult> {
        use crate::codecs::decode::internal_transfer_batch_from_abandon_response;
        use crate::proto::transfer::v1::AbandonInternalTransferBatchRequest;
        abandon_key_refusal(idempotency_key)?;
        let req = AbandonInternalTransferBatchRequest {
            idempotency_key: idempotency_key.to_owned(),
            ..Default::default()
        };
        let client = self.connect_client();
        let resp = super::unary::await_auth(
            &self.ctx.factory,
            "/transfer.v1.InternalTransferService/AbandonInternalTransferBatch",
            req,
            |req, opts| client.abandon_internal_transfer_batch_with_options(req, opts),
        )
        .await?
        .into_owned();
        internal_transfer_batch_from_abandon_response(&resp)
    }

    /// Read the batch stored under the idempotency key [`Self::batch_create`]
    /// sent, without changing anything: for a create whose answer was lost,
    /// it answers the batch's outcome as [`Self::batch_create`] answered it,
    /// and the stored request's fingerprint in `request_hash`.
    ///
    /// Unlike [`Self::abandon_batch`] it never abandons the key: a key no
    /// batch was submitted under answers an [`crate::errors::Error::Api`]
    /// with code `ERROR_CODE_NOT_FOUND`, and the key stays free. An abandoned
    /// key reads `abandoned`, with no request ID, legs or fingerprint.
    ///
    /// With `legs`, the legs given to [`Self::batch_create`] in the same
    /// order, it sends their fingerprint
    /// ([`crate::codecs::internal_transfer_batch_request_hash`] of the legs
    /// [`Self::batch_create`] sends) as `expected_request_hash`: a batch from
    /// another request under the key is refused with an
    /// [`crate::errors::Error::Api`] for which
    /// [`crate::errors::Error::is_batch_request_hash_mismatch`] is true. The
    /// legs are refused before sending as [`Self::batch_create`] refuses them.
    /// `None` reads the batch unchecked. A checked read whose reply names
    /// another fingerprint than the one sent is an
    /// [`crate::errors::Error::ResponseContract`]: it never answers another
    /// request's batch.
    ///
    /// A batch refused before it received a request ID can be read only this
    /// way: it reads `refused` with an empty `request_id`. One refused later
    /// keeps its request ID.
    ///
    /// It needs the read permission on every source account of the batch,
    /// not the move permission, and no MFA. A source account the caller may
    /// not read is refused with [`crate::errors::Error::PermissionDenied`]
    /// (`permission_denied`), where [`Self::get_batch`] answers not found; a
    /// source whose owner cannot be verified answers `unavailable`, which is
    /// retryable. An idempotency key that is empty or over 128 characters is
    /// refused before sending. A reply that breaks
    /// the contract is an [`crate::errors::Error::ResponseContract`].
    pub async fn get_batch_by_key(
        &self,
        idempotency_key: &str,
        legs: Option<Vec<crate::models::InternalTransferBatchLeg>>,
    ) -> crate::errors::Result<crate::models::InternalTransferBatchResult> {
        use super::limits::IDEMPOTENCY_KEY_MAX_LEN;
        use crate::codecs::decode::internal_transfer_batch_from_get_by_key_response;
        use crate::errors::{Error, transfer_codes};
        use crate::proto::transfer::v1::GetInternalTransferBatchRequest;
        const OP: &str = "get_internal_transfer_batch";
        if let Some((message, rule, detail)) = length_refusal(
            OP,
            "idempotency_key",
            idempotency_key,
            IDEMPOTENCY_KEY_MAX_LEN,
        ) {
            // An empty key names neither of the request's keys.
            return Err(if idempotency_key.is_empty() {
                transfer_schema_refusal(message, "", "message.oneof", batch_key_oneof())
            } else {
                transfer_schema_refusal(message, "idempotency_key", rule, detail)
            });
        }
        if let Some(err) = super::violation_text::nul_refusal(
            transfer_codes::INVALID_REQUEST,
            "idempotency_key",
            idempotency_key,
        ) {
            return Err(err);
        }
        if idempotency_key.trim().is_empty() {
            return Err(Error::code_refusal(
                transfer_codes::INVALID_REQUEST,
                format!("{OP} idempotency_key must not be blank"),
            ));
        }
        let expected_request_hash = match legs {
            None => None,
            Some(legs) => {
                let legs = self.fingerprint_legs(&legs)?;
                Some(crate::codecs::internal_transfer_batch_request_hash(&legs).to_vec())
            }
        };
        let req = GetInternalTransferBatchRequest {
            idempotency_key: idempotency_key.to_owned(),
            expected_request_hash: expected_request_hash.clone(),
            ..Default::default()
        };
        let client = self.connect_client();
        let resp = super::unary::await_auth(
            &self.ctx.factory,
            "/transfer.v1.InternalTransferService/GetInternalTransferBatch",
            req,
            |req, opts| client.get_internal_transfer_batch_with_options(req, opts),
        )
        .await?
        .into_owned();
        let batch = internal_transfer_batch_from_get_by_key_response(&resp)?;
        // A checked read answers only the batch of the request it named: a
        // stored batch with another fingerprint is the server's
        // BATCH_REQUEST_HASH_MISMATCH, never an answer.
        if let Some(expected) = expected_request_hash
            && batch.status != "abandoned"
            && batch.request_hash.as_deref() != Some(expected.as_slice())
        {
            let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
            return Err(crate::errors::Error::response_contract(
                "GetInternalTransferBatch",
                format!(
                    "checked read answered request_hash {}, not the expected {}",
                    hex(batch.request_hash.as_deref().unwrap_or_default()),
                    hex(&expected)
                ),
            ));
        }
        Ok(batch)
    }

    /// [`Self::abandon_batch`] that acts only on the batch `params` created:
    /// pass the [`crate::models::BatchCreateInternalTransfersParams`] given to
    /// [`Self::batch_create`], its idempotency key and its legs in order.
    ///
    /// It sends the key and the request's fingerprint,
    /// [`crate::codecs::internal_transfer_batch_request_hash`] of the legs
    /// [`Self::batch_create`] sends for `params`, as `expected_request_hash`.
    /// If a batch from another request is stored under the key, it is refused
    /// with an [`crate::errors::Error::Api`] for which
    /// [`crate::errors::Error::is_batch_request_hash_mismatch`] is true
    /// (`ERROR_CODE_BATCH_REQUEST_HASH_MISMATCH`): the key and the funds are
    /// unchanged, and it is not retryable. Otherwise it answers as
    /// [`Self::abandon_batch`] does; a key that is free or already abandoned
    /// answers `abandoned`. Its key is refused before sending as
    /// [`Self::abandon_batch`] refuses it, first; then its legs as
    /// [`Self::batch_create`] refuses them, with
    /// [`crate::errors::Error::Validation`], as the API reads only their
    /// fingerprint. Convert them with the same catalogs and default
    /// sub-account the create used.
    pub async fn abandon_batch_matching(
        &self,
        params: crate::models::BatchCreateInternalTransfersParams,
    ) -> crate::errors::Result<crate::models::InternalTransferBatchResult> {
        use crate::codecs::decode::internal_transfer_batch_from_abandon_response;
        use crate::proto::transfer::v1::AbandonInternalTransferBatchRequest;
        abandon_key_refusal(&params.idempotency_key)?;
        let legs = self.fingerprint_legs(&params.legs)?;
        let hash = crate::codecs::internal_transfer_batch_request_hash(&legs);
        let req = AbandonInternalTransferBatchRequest {
            idempotency_key: params.idempotency_key,
            expected_request_hash: Some(hash.to_vec()),
            ..Default::default()
        };
        let client = self.connect_client();
        let resp = super::unary::await_auth(
            &self.ctx.factory,
            "/transfer.v1.InternalTransferService/AbandonInternalTransferBatch",
            req,
            |req, opts| client.abandon_internal_transfer_batch_with_options(req, opts),
        )
        .await?
        .into_owned();
        internal_transfer_batch_from_abandon_response(&resp)
    }

    /// The `BatchCreateInternalTransfersRequest` [`Self::batch_create`]
    /// sends for `params`, refused as the API refuses it: its schema (the
    /// legs, leg by leg, then the key), then its handler (a blank key, more
    /// than 500 legs, every leg's sub-account, then each leg's amount and
    /// destination ID). A leg's mistake is refused as
    /// [`Self::create`] refuses it, named under `legs[i]`.
    pub(crate) fn encode_batch_create(
        &self,
        params: crate::models::BatchCreateInternalTransfersParams,
    ) -> crate::errors::Result<crate::proto::transfer::v1::BatchCreateInternalTransfersRequest>
    {
        use super::held_rule::HeldRule;
        use super::limits::IDEMPOTENCY_KEY_MAX_LEN;
        use crate::errors::{Error, transfer_codes};
        use crate::proto::transfer::v1::BatchCreateInternalTransfersRequest;
        let mut held = HeldRule::default();
        let legs = self.read_batch_legs(&params.legs, &mut held);
        let key = &params.idempotency_key;
        if let Some((message, rule, detail)) = length_refusal(
            BATCH_CREATE_OP,
            "idempotency_key",
            key,
            IDEMPOTENCY_KEY_MAX_LEN,
        ) {
            held.hold_at(
                transfer_place::BATCH_KEY,
                transfer_schema_refusal(message, "idempotency_key", rule, detail),
            );
        } else if let Some(err) = super::violation_text::nul_refusal(
            transfer_codes::INVALID_REQUEST,
            "idempotency_key",
            key,
        ) {
            held.hold_at(transfer_place::BATCH_KEY, err);
        } else if key.trim().is_empty() {
            held.hold_at(
                transfer_place::BATCH_BLANK_KEY,
                Error::code_refusal(
                    transfer_codes::INVALID_REQUEST,
                    format!("{BATCH_CREATE_OP} idempotency_key must not be blank"),
                ),
            );
        }
        if let Some(err) = held.take_refusal() {
            return Err(err);
        }
        Ok(BatchCreateInternalTransfersRequest {
            legs,
            idempotency_key: params.idempotency_key,
            ..Default::default()
        })
    }

    /// The legs [`Self::batch_create`] sends for `legs`, for the fingerprint
    /// a batch read or abandon compares: the API never reads them, so a
    /// leg's refusal is an uncoded [`crate::errors::Error::Validation`] with
    /// the same message.
    fn fingerprint_legs(
        &self,
        legs: &[crate::models::InternalTransferBatchLeg],
    ) -> crate::errors::Result<Vec<crate::proto::transfer::v1::InternalTransferBatchLeg>> {
        use crate::errors::Error;
        let mut held = super::held_rule::HeldRule::default();
        let legs = self.read_batch_legs(legs, &mut held);
        match held.take_refusal() {
            None => Ok(legs),
            Some(Error::Api { message, .. }) => Err(Error::Validation(message)),
            Some(err) => Err(err),
        }
    }

    /// A batch's legs read for the wire, each mistake held in `held` where
    /// the API refuses it: no legs, `legs` / `repeated.min_items`; more than
    /// 500, in its handler before any leg's sub-account; then each leg's, as
    /// [`read_transfer_leg`] holds them.
    fn read_batch_legs(
        &self,
        legs: &[crate::models::InternalTransferBatchLeg],
        held: &mut super::held_rule::HeldRule,
    ) -> Vec<crate::proto::transfer::v1::InternalTransferBatchLeg> {
        use super::limits::{BATCH_TRANSFER_LEGS_MAX, BATCH_TRANSFER_LEGS_MIN};
        use crate::errors::{Error, transfer_codes};
        use crate::proto::transfer::v1::{
            InternalTransferBatchLeg, internal_transfer_batch_leg::Destination,
        };
        let count = format!(
            "{BATCH_CREATE_OP} takes {BATCH_TRANSFER_LEGS_MIN} to {BATCH_TRANSFER_LEGS_MAX} legs, not {}",
            legs.len()
        );
        if legs.len() < BATCH_TRANSFER_LEGS_MIN {
            held.hold_at(
                transfer_place::LEGS,
                transfer_schema_refusal(
                    count,
                    "legs",
                    "repeated.min_items",
                    super::violation_text::min_items(BATCH_TRANSFER_LEGS_MIN),
                ),
            );
        } else if legs.len() > BATCH_TRANSFER_LEGS_MAX {
            // The schema sets no maximum: the handler counts the legs.
            held.hold_at(
                transfer_place::TOO_MANY_LEGS,
                Error::code_refusal(transfer_codes::INVALID_REQUEST, count),
            );
        }
        legs.iter()
            .enumerate()
            .map(|(index, leg)| {
                let wire =
                    read_transfer_leg(&self.ctx, TransferLeg::of_leg(leg), Some(index), held);
                let mut out = InternalTransferBatchLeg {
                    subaccount_id: wire.subaccount_id,
                    asset_id: leg.asset_id,
                    destination: wire.destination.map(|destination| match destination {
                        TransferDestination::Account(id) => Destination::DestinationAccountId(id),
                        TransferDestination::Subaccount(id) => {
                            Destination::DestinationSubaccountId(id)
                        }
                        TransferDestination::Address(address) => {
                            Destination::DestinationSmartAccountAddress(address)
                        }
                    }),
                    ..Default::default()
                };
                if let Some(amount_e18) = wire.amount_e18 {
                    *out.amount_e18.get_or_insert_default() = amount_e18;
                }
                out
            })
            .collect()
    }
}

#[derive(Debug, Clone, Default)]
pub struct GetSubaccountOpts {
    pub include_api_keys: bool,
    pub include_members: bool,
    pub include_invites: bool,
    pub include_policy: bool,
    /// Also return the sub-account's current balances
    /// ([`crate::models::GetSubaccountResult::balances`]). It needs the
    /// `READ_BALANCES` action on the sub-account (its role, its attached
    /// policy and, for an API key, the key's policy), or the read fails with
    /// [`crate::Error::Api`], code `AUTH_SUBACCOUNT_ACCESS_DENIED`
    /// ([`crate::Error::auth_code`]). A main account's API key is refused so
    /// too: only a key of the sub-account itself reads its balances. Another
    /// sub-account's key cannot read the sub-account at all, with or without
    /// balances: `AUTH_RESOURCE_NOT_FOUND`. When balances cannot be
    /// read right now the read fails with the retryable
    /// `AUTH_TEMPORARILY_UNAVAILABLE`; send it again, or leave this unset to
    /// get the rest of the view.
    pub include_balances: bool,
    pub invites_direction: String,
}

impl SubAccountsService {
    /// Subscribe to the sub-accounts the account owns
    /// (`private:auth:subaccounts:acc_{account}:proto`). An API key needs
    /// `READ_SUBACCOUNTS`; a token refusal carries that read's error code.
    /// Sub-accounts the account holds a delegated role on are on a separate
    /// stream for signed-in sessions only, which this API-key SDK does not
    /// subscribe to.
    pub async fn subscribe(
        &self,
        account_id: Option<&str>,
    ) -> crate::errors::Result<crate::realtime::TypedSubscription<crate::models::SubAccount>> {
        let account = super::scope::resolve_account_channel_id(&self.ctx, account_id)?;
        let channel = format!("private:auth:subaccounts:{account}:proto");
        self.ctx
            .realtime
            .subscribe_proto(&channel, crate::codecs::decode::subaccount_from_bytes)
            .await
    }

    /// Subscribe to private API key updates for an account.
    pub async fn subscribe_api_keys(
        &self,
        account_id: Option<&str>,
    ) -> crate::errors::Result<crate::realtime::TypedSubscription<crate::models::ApiKeySummary>>
    {
        let account = super::scope::resolve_account_channel_id(&self.ctx, account_id)?;
        let channel = format!("private:auth:api-keys:{account}:proto");
        self.ctx
            .realtime
            .subscribe_proto(&channel, crate::codecs::decode::api_key_from_bytes)
            .await
    }

    /// List the sub-accounts the key or session reaches. An API key needs
    /// `READ_SUBACCOUNTS` on its API-key policy; a key scoped to a
    /// sub-account sees only that sub-account.
    pub async fn list(
        &self,
        req: crate::proto::auth::v1::ListSubaccountsRequest,
    ) -> crate::errors::Result<crate::models::SubAccountsList> {
        use crate::codecs::decode::subaccounts_list_from_proto;
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/auth.v1.SubaccountService/ListSubaccounts",
                req,
                |req, opts| client.list_subaccounts_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        subaccounts_list_from_proto(&resp)
    }

    /// Read a sub-account's aggregated view. An API key needs
    /// `READ_SUBACCOUNTS`; the members and invites expansions are left out,
    /// rather than failing the call, for a key without
    /// `READ_SUBACCOUNT_MEMBERS` or `READ_SUBACCOUNT_INVITES`. A sub-account
    /// outside the key's scope answers `not_found`. With
    /// [`GetSubaccountOpts::include_balances`] the result also carries the
    /// sub-account's balances (an empty list when it holds none); without it
    /// `balances` is `None`.
    ///
    /// `subaccount_id` is the sub-account's public ID as `sub_accounts.list`
    /// and REST return it: `acc_` and the base58 ID. A bare ID, any other
    /// spelling, or one that names 0, is refused with `Error::Validation`
    /// before sending.
    pub async fn get(
        &self,
        subaccount_id: &str,
        opts: GetSubaccountOpts,
    ) -> crate::errors::Result<crate::models::GetSubaccountResult> {
        use crate::codecs::decode::{get_subaccount_from_proto, invite_direction_from_label};
        use crate::proto::auth::v1::GetSubaccountRequest;
        let invites_direction = invite_direction_from_label(&opts.invites_direction)
            .map_err(crate::errors::Error::validation)?;
        let req_subaccount_id =
            crate::codecs::scalars::parse_account_id(subaccount_id, "subaccount_id")?;
        let req = GetSubaccountRequest {
            subaccount_id: req_subaccount_id,
            include_api_keys: opts.include_api_keys,
            include_members: opts.include_members,
            include_invites: opts.include_invites,
            include_policy: opts.include_policy,
            include_balances: opts.include_balances,
            invites_direction: invites_direction.into(),
            ..Default::default()
        };
        let client = crate::connect::auth::v1::SubaccountViewServiceClient::new(
            self.ctx.factory.transport(),
            self.ctx.factory.connect_config(),
        );
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/auth.v1.SubaccountViewService/GetSubaccount",
                req,
                |req, opts| client.get_subaccount_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        let mut result = get_subaccount_from_proto(&resp)?;
        // A read by ID must answer the sub-account it asked for.
        if let Some(subaccount) = &result.subaccount {
            crate::codecs::decode::require_echoed_id(
                "GetSubaccount",
                "subaccount_id",
                &subaccount.subaccount_id,
                &crate::public_id::text(
                    crate::public_id::fields::auth_v1::get_subaccount_request::SUBACCOUNT_ID,
                    req_subaccount_id,
                ),
            )?;
        }
        result.balances = if opts.include_balances {
            Some(result.balances.unwrap_or_default())
        } else {
            None
        };
        Ok(result)
    }

    /// List a sub-account's members. API keys can call it with
    /// `READ_SUBACCOUNT_MEMBERS` on their API-key policy. A request that
    /// leaves `subaccount_id` 0 lists the configured default sub-account's.
    pub async fn list_members(
        &self,
        mut req: crate::proto::auth::v1::ListSubaccountMembersRequest,
    ) -> crate::errors::Result<crate::models::SubAccountMembersList> {
        use crate::codecs::decode::subaccount_members_list_from_proto;
        req.subaccount_id = super::scope::plain_subaccount(&self.ctx, req.subaccount_id)?;
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/auth.v1.SubaccountService/ListSubaccountMembers",
                req,
                |req, opts| client.list_subaccount_members_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        subaccount_members_list_from_proto(&resp)
    }

    /// List a sub-account's invites. An API key needs
    /// `READ_SUBACCOUNT_INVITES`.
    pub async fn list_invites(
        &self,
        req: crate::proto::auth::v1::ListSubaccountInvitesRequest,
    ) -> crate::errors::Result<crate::models::SubAccountInvitesList> {
        use crate::codecs::decode::subaccount_invites_list_from_proto;
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/auth.v1.SubaccountService/ListSubaccountInvites",
                req,
                |req, opts| client.list_subaccount_invites_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        subaccount_invites_list_from_proto(&resp)
    }

    /// List a sub-account's activity. An API key needs
    /// `READ_SUBACCOUNT_ACTIVITY`. A request that leaves `subaccount_id` 0
    /// lists the configured default sub-account's. It carries the same
    /// events, and the same details, as [`Self::list_account_activity`].
    pub async fn list_activity(
        &self,
        mut req: crate::proto::auth::v1::ListSubaccountEventsRequest,
    ) -> crate::errors::Result<crate::models::SubAccountActivityList> {
        use crate::codecs::decode::subaccount_activity_list_from_proto;
        super::limits::check_limit(
            "sub_accounts.list_activity",
            req.limit,
            super::limits::SUBACCOUNT_EVENTS_LIMIT_MAX,
        )?;
        req.subaccount_id = super::scope::plain_subaccount(&self.ctx, req.subaccount_id)?;
        let client = crate::connect::auth::v1::SubaccountViewServiceClient::new(
            self.ctx.factory.transport(),
            self.ctx.factory.connect_config(),
        );
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/auth.v1.SubaccountViewService/ListSubaccountActivity",
                req,
                |req, opts| client.list_subaccount_activity_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        Ok(subaccount_activity_list_from_proto(&resp))
    }

    /// List the security and activity events of the main account and its
    /// sub-accounts in one feed, newest first
    /// (`auth.v1.AccountActivityService/ListAccountActivity`): sign-ins, API
    /// key, MFA, policy, member, invite and saved-destination changes, and
    /// the security events of guard signers (`guard_signer`), the withdraw
    /// and internal transfer whitelists (`withdraw_whitelist`,
    /// `internal_transfer_whitelist`), auto-withdraw rules
    /// (`auto_withdraw_rule`) and bridge deposit pauses (`bridge_deposits`),
    /// whose details read as [`crate::models::ActivityDetails::GuardSigner`],
    /// `Whitelist`, `AutoWithdrawRule` and `BridgeDeposits`. A change the
    /// chain confirms has the system actor with
    /// [`crate::models::ActivitySystemReason::ChainConfirmed`], and its
    /// details name the confirming transaction, whose block time can be
    /// earlier than the event's own time, when Polyester recorded it. Only
    /// the main account's own session, or an API key with
    /// `READ_ACCOUNT_ACTIVITY`, may call it; a key scoped to a sub-account
    /// reads only that sub-account's events.
    ///
    /// Every filter of `req` narrows the feed and is sent as given:
    /// `subaccount_ids` with `include_main_account` select the accounts
    /// (neither: the main account and every sub-account the caller may
    /// read), and `entity_kinds`, `event_actions`, `sources`, `api_key_id`,
    /// `start_time` and `end_time` narrow the events. A filter on a category
    /// or action the API does not record returns no events. Follow
    /// `next_page_token` with the same filters. A `limit` above 200 is
    /// refused before sending; 0 takes the server's default of 50.
    pub async fn list_account_activity(
        &self,
        req: crate::proto::auth::v1::ListAccountActivityRequest,
    ) -> crate::errors::Result<crate::models::AccountActivityList> {
        use crate::codecs::decode::account_activity_list_from_proto;
        super::limits::check_limit(
            "sub_accounts.list_account_activity",
            req.limit,
            super::limits::ACCOUNT_ACTIVITY_LIMIT_MAX,
        )?;
        let client = crate::connect::auth::v1::AccountActivityServiceClient::new(
            self.ctx.factory.transport(),
            self.ctx.factory.connect_config(),
        );
        let resp = super::unary::await_auth(
            &self.ctx.factory,
            "/auth.v1.AccountActivityService/ListAccountActivity",
            req,
            |req, opts| client.list_account_activity_with_options(req, opts),
        )
        .await?
        .into_owned();
        account_activity_list_from_proto(&resp)
    }
}

impl AddressBookService {
    /// Subscribe to invalidations of the account's own address book
    /// (`private:auth:address-books:acc_{account}:proto`). An API key needs
    /// `READ_ADDRESS_BOOK`; a token refusal carries that read's error code.
    /// Address books of sub-accounts read through a sub-account role are on
    /// a separate stream for signed-in sessions only.
    pub async fn subscribe(
        &self,
        account_id: Option<&str>,
    ) -> crate::errors::Result<
        crate::realtime::TypedSubscription<crate::models::AddressBookViewInvalidation>,
    > {
        let account = super::scope::resolve_account_channel_id(&self.ctx, account_id)?;
        let channel = format!("private:auth:address-books:{account}:proto");
        self.ctx
            .realtime
            .subscribe_proto(
                &channel,
                crate::codecs::decode::address_book_invalidation_from_bytes,
            )
            .await
    }

    /// Alias for [`Self::subscribe`] (Go `SubscribeViewInvalidations` parity).
    pub async fn subscribe_view_invalidations(
        &self,
        root_account_public_id: Option<&str>,
    ) -> crate::errors::Result<
        crate::realtime::TypedSubscription<crate::models::AddressBookViewInvalidation>,
    > {
        self.subscribe(root_account_public_id).await
    }

    /// List the address books. A key scoped to the main account needs
    /// `READ_ADDRESS_BOOK` (or `MANAGE_ADDRESS_BOOK`) for the main account's
    /// book, as a sub-account's book already needed; without it the read is
    /// refused with `permission_denied` and `AUTH_SUBACCOUNT_ACCESS_DENIED`.
    /// The other address-book reads (entries, transfer counterparties and
    /// destinations, internal-transfer whitelist) follow the same rule.
    ///
    /// The address-book calls that take a request with a `subaccount_id`
    /// send the configured default sub-account when it is 0 (unset), as the
    /// typed helpers do; a non-zero one is sent unchanged.
    pub async fn list_books(
        &self,
        req: crate::proto::auth::v1::ListAddressBooksRequest,
    ) -> crate::errors::Result<crate::models::AddressBooksList> {
        use crate::codecs::decode::list_books_from_proto;
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/auth.v1.AddressBookService/ListAddressBooks",
                req,
                |req, opts| client.list_address_books_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        Ok(list_books_from_proto(&resp))
    }

    pub async fn list_entries(
        &self,
        mut req: crate::proto::auth::v1::ListAddressBookEntriesRequest,
    ) -> crate::errors::Result<crate::models::AddressBookEntriesList> {
        use crate::codecs::decode::list_entries_from_proto;
        super::limits::check_limit(
            "address_book.list_entries",
            req.limit,
            super::limits::ADDRESS_BOOK_PAGE_LIMIT_MAX,
        )?;
        req.subaccount_id = super::scope::plain_subaccount(&self.ctx, req.subaccount_id)?;
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/auth.v1.AddressBookService/ListAddressBookEntries",
                req,
                |req, opts| client.list_address_book_entries_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        list_entries_from_proto(&resp)
    }

    pub async fn list_transfer_counterparties(
        &self,
        mut req: crate::proto::auth::v1::ListTransferCounterpartiesRequest,
    ) -> crate::errors::Result<crate::models::TransferCounterpartiesList> {
        use crate::codecs::decode::list_counterparties_from_proto;
        super::limits::check_limit(
            "address_book.list_transfer_counterparties",
            req.limit,
            super::limits::ADDRESS_BOOK_RECENT_LIMIT_MAX,
        )?;
        req.subaccount_id = super::scope::plain_subaccount(&self.ctx, req.subaccount_id)?;
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/auth.v1.AddressBookService/ListTransferCounterparties",
                req,
                |req, opts| client.list_transfer_counterparties_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        list_counterparties_from_proto(&resp)
    }

    pub async fn list_transfer_destinations(
        &self,
        mut req: crate::proto::auth::v1::ListTransferDestinationsRequest,
    ) -> crate::errors::Result<crate::models::AddressBookTransferDestinationsList> {
        use crate::codecs::decode::list_destinations_from_proto;
        super::limits::check_limit(
            "address_book.list_transfer_destinations",
            req.limit,
            super::limits::ADDRESS_BOOK_PAGE_LIMIT_MAX,
        )?;
        req.subaccount_id = super::scope::plain_subaccount(&self.ctx, req.subaccount_id)?;
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/auth.v1.AddressBookService/ListTransferDestinations",
                req,
                |req, opts| client.list_transfer_destinations_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        list_destinations_from_proto(&resp)
    }

    pub async fn list_internal_transfer_whitelist_entries(
        &self,
        mut req: crate::proto::auth::v1::ListInternalTransferWhitelistEntriesRequest,
    ) -> crate::errors::Result<crate::models::InternalTransferWhitelistEntriesList> {
        use crate::codecs::decode::list_internal_whitelist_from_proto;
        super::limits::check_limit(
            "address_book.list_internal_transfer_whitelist_entries",
            req.limit,
            super::limits::ADDRESS_BOOK_PAGE_LIMIT_MAX,
        )?;
        req.subaccount_id = super::scope::plain_subaccount(&self.ctx, req.subaccount_id)?;
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/auth.v1.AddressBookService/ListInternalTransferWhitelistEntries",
                req,
                |req, opts| client.list_internal_transfer_whitelist_entries_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        list_internal_whitelist_from_proto(&resp)
    }

    pub async fn get_withdraw_whitelist_view(
        &self,
        mut req: crate::proto::auth::v1::GetWithdrawWhitelistViewRequest,
    ) -> crate::errors::Result<Option<crate::models::WithdrawWhitelistView>> {
        use crate::codecs::decode::withdraw_whitelist_view_from_proto;
        req.subaccount_id = super::scope::plain_subaccount(&self.ctx, req.subaccount_id)?;
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/auth.v1.AddressBookService/GetWithdrawWhitelistView",
                req,
                |req, opts| client.get_withdraw_whitelist_view_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        Ok(withdraw_whitelist_view_from_proto(&resp))
    }

    /// Read the composed address-book view: books, entries, recent
    /// destinations, tags and the withdraw whitelist, with the public IDs
    /// `list_entries` and the other reads return. Set `minimum_view_revision`
    /// on the request to read a view at least as recent as an invalidation's
    /// `view_revision`.
    pub async fn get_view(
        &self,
        mut req: crate::proto::auth::v1::GetAddressBookViewRequest,
    ) -> crate::errors::Result<crate::models::AddressBookView> {
        use crate::codecs::decode::address_book_view_from_proto;
        super::limits::check_limit(
            "address_book.get_view",
            req.limit,
            super::limits::ADDRESS_BOOK_RECENT_LIMIT_MAX,
        )?;
        req.subaccount_id = super::scope::plain_subaccount(&self.ctx, req.subaccount_id)?;
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/auth.v1.AddressBookService/GetAddressBookView",
                req,
                |req, opts| client.get_address_book_view_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        address_book_view_from_proto(&resp)
    }

    /// Build an update request that selects `new_tags` via FieldMask.
    ///
    /// When `tag_ids` is not selected, currently attached tags are preserved
    /// and these tags are created and appended in the same protected update.
    pub fn update_entry_request_with_new_tags(
        address_book_entry_id: u64,
        new_tags: Vec<crate::proto::auth::v1::AddressBookTagInput>,
        expected_revision: u64,
    ) -> crate::proto::auth::v1::UpdateAddressBookEntryRequest {
        use crate::proto::auth::v1::{AddressBookEntryUpdateSpec, UpdateAddressBookEntryRequest};
        use buffa_types::google::protobuf::FieldMask;

        UpdateAddressBookEntryRequest {
            address_book_entry_id,
            expected_revision,
            entry: AddressBookEntryUpdateSpec {
                new_tags,
                ..Default::default()
            }
            .into(),
            update_mask: FieldMask {
                paths: vec!["new_tags".into()],
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }
    }

    /// A `subaccount_id` of 0 (unset) takes the configured default
    /// sub-account, as the typed helpers do; a non-zero one is sent unchanged.
    pub async fn create_entry(
        &self,
        mut req: crate::proto::auth::v1::CreateAddressBookEntryRequest,
    ) -> crate::errors::Result<crate::models::AddressBookEntry> {
        use crate::codecs::decode::entry_from_create_proto;
        req.subaccount_id = super::scope::plain_subaccount(&self.ctx, req.subaccount_id)?;
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/auth.v1.AddressBookService/CreateAddressBookEntry",
                req,
                |req, opts| client.create_address_book_entry_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        entry_from_create_proto(&resp)
    }

    pub async fn update_entry(
        &self,
        req: crate::proto::auth::v1::UpdateAddressBookEntryRequest,
    ) -> crate::errors::Result<crate::models::AddressBookEntry> {
        use crate::codecs::decode::entry_from_update_proto;
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/auth.v1.AddressBookService/UpdateAddressBookEntry",
                req,
                |req, opts| client.update_address_book_entry_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        entry_from_update_proto(&resp)
    }

    pub async fn delete_entry(
        &self,
        req: crate::proto::auth::v1::DeleteAddressBookEntryRequest,
    ) -> crate::errors::Result<()> {
        let client = self.connect_client();
        {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/auth.v1.AddressBookService/DeleteAddressBookEntry",
                req,
                |req, opts| client.delete_address_book_entry_with_options(req, opts),
            )
            .await?;
        }
        Ok(())
    }

    /// Sends `req` as built: `target_subaccount_id` names the address book the
    /// entry is copied to (0 is the main account's), so the configured default
    /// sub-account is not applied to it.
    pub async fn copy_entry(
        &self,
        req: crate::proto::auth::v1::CopyAddressBookEntryRequest,
    ) -> crate::errors::Result<crate::models::AddressBookEntry> {
        use crate::codecs::decode::entry_from_copy_proto;
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/auth.v1.AddressBookService/CopyAddressBookEntry",
                req,
                |req, opts| client.copy_address_book_entry_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        entry_from_copy_proto(&resp)
    }

    /// A `subaccount_id` of 0 (unset) takes the configured default
    /// sub-account, as the typed helpers do; a non-zero one is sent unchanged.
    pub async fn create_tag(
        &self,
        mut req: crate::proto::auth::v1::CreateAddressBookTagRequest,
    ) -> crate::errors::Result<crate::models::AddressBookTag> {
        use crate::codecs::decode::tag_from_create_proto;
        req.subaccount_id = super::scope::plain_subaccount(&self.ctx, req.subaccount_id)?;
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/auth.v1.AddressBookService/CreateAddressBookTag",
                req,
                |req, opts| client.create_address_book_tag_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        tag_from_create_proto(&resp)
    }

    pub async fn update_tag(
        &self,
        req: crate::proto::auth::v1::UpdateAddressBookTagRequest,
    ) -> crate::errors::Result<crate::models::AddressBookTag> {
        use crate::codecs::decode::tag_from_update_proto;
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/auth.v1.AddressBookService/UpdateAddressBookTag",
                req,
                |req, opts| client.update_address_book_tag_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        tag_from_update_proto(&resp)
    }

    pub async fn delete_tag(
        &self,
        req: crate::proto::auth::v1::DeleteAddressBookTagRequest,
    ) -> crate::errors::Result<()> {
        let client = self.connect_client();
        {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/auth.v1.AddressBookService/DeleteAddressBookTag",
                req,
                |req, opts| client.delete_address_book_tag_with_options(req, opts),
            )
            .await?;
        }
        Ok(())
    }
}

#[cfg(feature = "ledger-reads")]
impl TransfersService {
    /// List ledger transfers. An unset `subaccount_id` takes the configured
    /// default sub-account, as the typed helpers do; a sub-account set on
    /// `req` is sent unchanged.
    ///
    /// `reversed` lists newest first; `false` lists oldest first.
    /// `transfer_code` lists only transfers with that reason: a
    /// `ledger.v1.TransferCode`, the number a row carries in
    /// [`crate::models::LedgerTransfer::transfer_type`] (for example 1000 for
    /// `DEPOSIT`); unset (0) lists every reason. A value this SDK does not
    /// name is sent as given, but a negative one is refused with
    /// [`crate::Error::Validation`] before sending. A page token is bound to
    /// the filters it was returned for: continue with the same subaccount,
    /// `transfer_code`, time bounds and `reversed`. An empty
    /// `next_page_token` ends paging.
    ///
    /// `ts_min_us` and `ts_max_us` are inclusive bounds in UTC epoch
    /// microseconds. Without `ts_min_us` (or with 0) the pages lead through
    /// the whole transfer history up to `ts_max_us`, so follow
    /// `next_page_token` until it is empty. A set `ts_min_us` limits the
    /// range to at most 31 days: without `ts_max_us` it ends at the server's
    /// clock, which refuses a `ts_min_us` alone more than 31 days back with
    /// `ERROR_CODE_TIME_RANGE_TOO_LONG`, and bounds further apart than 31
    /// days are refused before sending with that code. An explicit
    /// `ts_max_us` of 0 answers an empty page.
    pub async fn list(
        &self,
        mut req: crate::proto::ledger::read::v1::ListTransfersRequest,
    ) -> crate::errors::Result<crate::models::TransfersList> {
        use crate::codecs::decode::transfers_list_from_proto;
        super::limits::check_limit(
            "transfers.list",
            req.limit,
            super::limits::LIST_TRANSFERS_LIMIT_MAX,
        )?;
        super::limits::check_transfer_code("transfers.list", req.transfer_code)?;
        req.subaccount_id = super::scope::optional_subaccount(&self.ctx, req.subaccount_id)?;
        super::limits::check_transfer_range("transfers.list", req.ts_min_us, req.ts_max_us)?;
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/ledger.read.v1.LedgerReadService/ListTransfers",
                req,
                |req, opts| client.list_transfers_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        transfers_list_from_proto(&resp)
    }

    /// Subscribe to private transfer updates.
    ///
    /// Each publication batches transfer legs; every leg arrives on its own,
    /// oldest first. `(transfer_id, account_code, is_debit)` identifies a leg,
    /// and a later leg with the same identity replaces the earlier one: do not
    /// drop it as a duplicate, it can carry details the first one lacked. A
    /// deposit or withdrawal leg whose details take longer than a few minutes
    /// arrives without its flow ID, external chain or address, and usually
    /// again once they are known.
    pub async fn subscribe(
        &self,
        account_id: Option<&str>,
    ) -> crate::errors::Result<crate::realtime::TypedSubscription<crate::models::LedgerTransfer>>
    {
        let account = super::scope::resolve_account_channel_id(&self.ctx, account_id)?;
        let channel = format!("private:ledger:transfers:{account}:proto");
        self.ctx
            .realtime
            .subscribe_proto_batch(
                &channel,
                crate::codecs::decode::ledger_transfer_batch_from_bytes,
            )
            .await
    }
}

#[cfg(feature = "analytics")]
impl ChainAnalyticsService {
    /// The supply of one zipped asset over a window (a public read, sent
    /// unsigned), as the API answers it.
    ///
    /// The answer is a dense grid of UTC-aligned buckets: `start_ts_sec` is
    /// the window's start and `end_ts_sec` its inclusive end (the time of the
    /// request when 0), each rounded down to a multiple of the bucket
    /// duration (`1m`, `5m`, `1h`, `1d`, ...); `points` is
    /// `(end_ts_sec - start_ts_sec) / bucket + 1`, and every value column
    /// holds exactly `points` values, value `i` being the bucket that starts
    /// at `start_ts_sec + i * bucket`. Each value is the level at the end of
    /// its bucket, except the last, which is the level at the window's end:
    /// the requested `end_ts_sec` (or the time of the request when 0), which
    /// can be earlier than that bucket's end. The returned `end_ts_sec` is the
    /// last bucket's start, not that time, so two reads that return the same
    /// `end_ts_sec` can differ in their last value. A bucket with no new
    /// record repeats the level before it, and a `0` before the first record
    /// means no recorded value yet, not a recorded zero.
    pub async fn get_zipped_asset_supply(
        &self,
        zipped_asset_id: u32,
        range_key: &str,
        bucket: &str,
        start_ts_sec: u32,
        end_ts_sec: u32,
    ) -> crate::errors::Result<crate::models::ApiData> {
        use crate::codecs::analytics::resolve_analytics_range;
        use crate::codecs::decode::api_data_from_proto;
        use crate::proto::chain::analytics::v1::GetZippedAssetSupplyRequest;
        let req = GetZippedAssetSupplyRequest {
            zipped_asset_id,
            range: resolve_analytics_range(range_key)?.into(),
            bucket: bucket.to_owned(),
            start_ts_sec,
            end_ts_sec,
            ..Default::default()
        };
        let client = self.connect_client();
        let resp = super::unary::await_public(client.get_zipped_asset_supply(req))
            .await?
            .into_owned();
        Ok(api_data_from_proto(&resp))
    }

    /// The supply of every route of a zipped asset group over a window (a
    /// public read, sent unsigned); every series shares one grid.
    ///
    /// The answer is a dense grid of UTC-aligned buckets: `start_ts_sec` is
    /// the window's start and `end_ts_sec` its inclusive end (the time of the
    /// request when 0), each rounded down to a multiple of the bucket
    /// duration (`1m`, `5m`, `1h`, `1d`, ...); `points` is
    /// `(end_ts_sec - start_ts_sec) / bucket + 1`, and every value column
    /// holds exactly `points` values, value `i` being the bucket that starts
    /// at `start_ts_sec + i * bucket`. Each value is the level at the end of
    /// its bucket, except the last, which is the level at the window's end:
    /// the requested `end_ts_sec` (or the time of the request when 0), which
    /// can be earlier than that bucket's end. The returned `end_ts_sec` is the
    /// last bucket's start, not that time, so two reads that return the same
    /// `end_ts_sec` can differ in their last value. A bucket with no new
    /// record repeats the level before it, and a `0` before the first record
    /// means no recorded value yet, not a recorded zero.
    pub async fn get_zipped_asset_supply_group(
        &self,
        group_id: &str,
        range_key: &str,
        bucket: &str,
        start_ts_sec: u32,
        end_ts_sec: u32,
    ) -> crate::errors::Result<crate::models::ApiData> {
        use crate::codecs::analytics::resolve_analytics_range;
        use crate::proto::chain::analytics::v1::GetZippedAssetSupplyGroupRequest;
        let req = GetZippedAssetSupplyGroupRequest {
            group_id: group_id.to_owned(),
            range: resolve_analytics_range(range_key)?.into(),
            bucket: bucket.to_owned(),
            start_ts_sec,
            end_ts_sec,
            ..Default::default()
        };
        let client = self.connect_client();
        let resp = super::unary::await_public(client.get_zipped_asset_supply_group(req))
            .await?
            .into_owned();
        crate::codecs::decode::zipped_asset_supply_group_from_proto(&resp)
    }

    /// The balances of one unified asset over a window (a public read, sent
    /// unsigned), as the API answers it.
    ///
    /// The answer is a dense grid of UTC-aligned buckets: `start_ts_sec` is
    /// the window's start and `end_ts_sec` its inclusive end (the time of the
    /// request when 0), each rounded down to a multiple of the bucket
    /// duration (`1m`, `5m`, `1h`, `1d`, ...); `points` is
    /// `(end_ts_sec - start_ts_sec) / bucket + 1`, and every value column
    /// holds exactly `points` values, value `i` being the bucket that starts
    /// at `start_ts_sec + i * bucket`. Each value is the level at the end of
    /// its bucket, except the last, which is the level at the window's end:
    /// the requested `end_ts_sec` (or the time of the request when 0), which
    /// can be earlier than that bucket's end. The returned `end_ts_sec` is the
    /// last bucket's start, not that time, so two reads that return the same
    /// `end_ts_sec` can differ in their last value. A bucket with no new
    /// record repeats the level before it, and a `0` before the first record
    /// means no recorded value yet, not a recorded zero.
    pub async fn get_unified_asset_balances(
        &self,
        asset_id: u32,
        range_key: &str,
        bucket: &str,
        start_ts_sec: u32,
        end_ts_sec: u32,
    ) -> crate::errors::Result<crate::models::ApiData> {
        use crate::codecs::analytics::resolve_analytics_range;
        use crate::codecs::decode::api_data_from_proto;
        use crate::errors::Error;
        use crate::proto::chain::analytics::v1::GetUnifiedAssetBalancesRequest;
        if asset_id == 0 {
            return Err(Error::validation("asset_id must be positive"));
        }
        let req = GetUnifiedAssetBalancesRequest {
            asset_id,
            range: resolve_analytics_range(range_key)?.into(),
            bucket: bucket.to_owned(),
            start_ts_sec,
            end_ts_sec,
            ..Default::default()
        };
        let client = self.connect_client();
        let resp = super::unary::await_public(client.get_unified_asset_balances(req))
            .await?
            .into_owned();
        Ok(api_data_from_proto(&resp))
    }
}

#[cfg(feature = "lifecycle")]
/// Refuse a flow ID that breaks the contract's rule on `flow_id`: 6 to 64
/// characters, `flow_` and then base58 (`^flow_[1-9A-HJ-NP-Za-km-z]+$`). An
/// empty, blank or padded one is refused, never trimmed.
fn check_flow_id(operation: &str, flow_id: &str) -> crate::errors::Result<()> {
    const BASE58: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
    let valid = (6..=64).contains(&flow_id.len())
        && flow_id
            .strip_prefix("flow_")
            .is_some_and(|tail| tail.bytes().all(|b| BASE58.contains(&b)));
    if !valid {
        return Err(crate::errors::Error::validation(format!(
            "{operation} flow_id must be `flow_` and base58, 6 to 64 characters"
        )));
    }
    Ok(())
}

#[cfg(feature = "lifecycle")]
impl LifecycleService {
    /// List lifecycle flows a chain transaction started (those with a
    /// `source_tx_hash`); a flow settled without one, such as a transfer
    /// between Trading accounts or a Trading withdrawal not yet sent to a
    /// chain, is not listed: an account reads those with
    /// [`Self::list_account_flows`]. A request that selects an account by its
    /// smart account address (`account_selector`, the only selector) returns
    /// the flows it owns and the transfers other accounts sent to it; each
    /// row's `participation` says which, and `participation` on the request
    /// narrows the list to one side (the server refuses it without a smart
    /// account address). A `page_token` is bound to the request it was
    /// returned for: only `limit` may change between pages. A public read,
    /// sent unsigned: a client without an API key can call it.
    ///
    /// `flow_kinds` and `flow_states` select several kinds and several
    /// states in one request: a flow is listed when its kind is one of
    /// `flow_kinds`, its state one of `flow_states` within `scope`, and it
    /// matches every other filter, so an open-only list of failed flows is
    /// empty. An empty list selects every value the scope allows; each row
    /// still has one `flow_kind`. Each list takes at most 100 entries,
    /// repeats counted and sent as given, in any order; more, an unspecified
    /// value or a value this SDK does not know is refused with
    /// [`crate::errors::Error::Validation`] before sending. Pass the same
    /// lists with every page token, and discard page tokens saved before
    /// these lists replaced `flow_kind` and `flow_state`.
    ///
    /// `start_ms` and `end_ms` bound the list's ordering time (inclusive,
    /// milliseconds since the epoch, UTC), and every filter reads within
    /// them. Without a start, a list in last-activity order reads the whole
    /// flow history up to the end, and its page tokens lead through all of
    /// it; one in started-at order reads the 7 days before the end. Without
    /// an end, it reads up to now on the server's clock. A start and an end
    /// read at most 31 days: further apart they are refused with
    /// [`crate::errors::Error::Validation`] before sending, and the server
    /// refuses a longer range it resolves with `ERROR_CODE_TIME_RANGE_TOO_LONG`.
    /// Read older history by stepping the range back. A page token carries the
    /// range of its first page: pass the same `start_ms` and `end_ms` with it.
    pub async fn list_flows(
        &self,
        req: crate::proto::chain::lifecycle::v1::ListFlowsRequest,
    ) -> crate::errors::Result<crate::models::LifecycleFlowsList> {
        use crate::codecs::decode::flows_list_from_proto;
        super::limits::check_limit(
            "lifecycle.list_flows",
            req.limit,
            super::limits::LIST_FLOWS_LIMIT_MAX,
        )?;
        super::limits::check_flow_filter("flow_kinds", &req.flow_kinds)?;
        super::limits::check_flow_filter("flow_states", &req.flow_states)?;
        super::limits::check_time_range(
            "lifecycle.list_flows",
            ("start_ms", req.start_ms),
            ("end_ms", req.end_ms),
            super::limits::FLOW_LIST_RANGE_MAX_MS,
        )?;
        let client = self.connect_client();
        // "/chain.lifecycle.v1.LifecycleReadService/ListFlows"
        let resp = super::unary::await_public(client.list_flows(req))
            .await?
            .into_owned();
        flows_list_from_proto(&resp)
    }

    /// One lifecycle flow by flow ID: its summary and its observed steps. A
    /// public read, sent unsigned: a client without an API key can call it.
    ///
    /// It finds the flows that carry a chain transaction (`source_tx_hash`),
    /// and the flows the ledger settled without one: each transfer of an
    /// atomic batch between Trading accounts, or a single transfer whose
    /// Polyester Chain transaction is not observed yet. Any other flow without
    /// a chain transaction, such as a Trading withdrawal not yet sent to a
    /// chain, is not found: its account reads it with
    /// [`Self::get_account_flow`].
    pub async fn get_flow(
        &self,
        flow_id: &str,
    ) -> crate::errors::Result<crate::models::LifecycleFlowDetail> {
        use crate::codecs::decode::flow_from_get_response;
        use crate::proto::chain::lifecycle::v1::GetFlowByIdRequest;
        check_flow_id("get_flow", flow_id)?;
        let req = GetFlowByIdRequest {
            flow_id: flow_id.to_owned(),
            ..Default::default()
        };
        let client = self.connect_client();
        // "/chain.lifecycle.v1.LifecycleReadService/GetFlowById"
        let resp = super::unary::await_public(client.get_flow_by_id(req))
            .await?
            .into_owned();
        let flow = flow_from_get_response(&resp)?;
        crate::codecs::decode::require_echoed_id(
            "GetFlowById",
            "flow_id",
            &flow.summary.intent_id,
            flow_id,
        )?;
        Ok(flow)
    }

    /// List the authenticated account's own lifecycle flows: the flows it
    /// owns and the transfers it receives, including those no chain
    /// transaction started, with the filters, ordering and pagination of
    /// [`Self::list_flows`]. Each row's `participation` is `owner` or
    /// `recipient`, and `participation` on the request narrows the list to
    /// one side.
    ///
    /// Signed with the session or API key; an API key needs
    /// `READ_FUNDING_FLOWS` on its policy. `subaccount_id` `None` takes the
    /// configured default sub-account, else the key's bound sub-account or
    /// the main account; `Some(0)` is refused. `limit` 0 asks for the
    /// server's default (100); one above 500, the contract's maximum, is
    /// refused before sending, as is an ID filter (`polyester_chain_ids`,
    /// `zipped_asset_ids`, `unified_asset_ids`) with more than 100 IDs, an ID
    /// of 0 or an ID listed twice, and a `flow_kinds` or `flow_states` list
    /// that [`Self::list_flows`] refuses. A `page_token` is bound to the
    /// account and the request it was returned for: only `limit` may change
    /// between pages. `start_ms` and `end_ms` bound the list as on
    /// [`Self::list_flows`]: without a start, the whole history in
    /// last-activity order and the 7 days before the end in started-at order,
    /// and at most 31 days when both are set.
    pub async fn list_account_flows(
        &self,
        mut req: crate::proto::chain::lifecycle::v1::ListAccountFlowsRequest,
    ) -> crate::errors::Result<crate::models::LifecycleFlowsList> {
        use super::limits::{
            ACCOUNT_FLOWS_ID_FILTER_MAX, FLOW_LIST_RANGE_MAX_MS, LIST_ACCOUNT_FLOWS_LIMIT_MAX,
            check_flow_filter, check_id_filter, check_limit, check_time_range,
        };
        use crate::codecs::decode::account_flows_list_from_proto;
        check_limit(
            "list_account_flows",
            req.limit,
            LIST_ACCOUNT_FLOWS_LIMIT_MAX,
        )?;
        for (field, ids) in [
            ("polyester_chain_ids", &req.polyester_chain_ids),
            ("zipped_asset_ids", &req.zipped_asset_ids),
            ("unified_asset_ids", &req.unified_asset_ids),
        ] {
            check_id_filter(field, ids, ACCOUNT_FLOWS_ID_FILTER_MAX)?;
        }
        check_flow_filter("flow_kinds", &req.flow_kinds)?;
        check_flow_filter("flow_states", &req.flow_states)?;
        check_time_range(
            "list_account_flows",
            ("start_ms", req.start_ms),
            ("end_ms", req.end_ms),
            FLOW_LIST_RANGE_MAX_MS,
        )?;
        req.subaccount_id = super::scope::optional_subaccount(&self.ctx, req.subaccount_id)?;
        let client = self.connect_client();
        let resp = super::unary::await_auth(
            &self.ctx.factory,
            "/chain.lifecycle.v1.LifecycleReadService/ListAccountFlows",
            req,
            |req, opts| client.list_account_flows_with_options(req, opts),
        )
        .await?
        .into_owned();
        account_flows_list_from_proto(&resp)
    }

    /// One lifecycle flow the authenticated account owns or receives, by
    /// flow ID, including one no chain transaction started: its summary,
    /// whose `participation` says which, and its observed steps. A flow the
    /// account takes no part in is not found. Signed like
    /// [`Self::list_account_flows`], with the account chosen by
    /// `subaccount_id` as there. A reply without the flow or its flow ID is
    /// an [`crate::errors::Error::ResponseContract`].
    pub async fn get_account_flow(
        &self,
        flow_id: &str,
        subaccount_id: SubAccountScope,
    ) -> crate::errors::Result<crate::models::LifecycleFlowDetail> {
        use crate::codecs::decode::account_flow_from_get_response;
        use crate::proto::chain::lifecycle::v1::GetAccountFlowRequest;
        check_flow_id("get_account_flow", flow_id)?;
        let req = GetAccountFlowRequest {
            subaccount_id: super::scope::resolve_subaccount(&self.ctx, subaccount_id)?,
            flow_id: flow_id.to_owned(),
            ..Default::default()
        };
        let client = self.connect_client();
        let resp = super::unary::await_auth(
            &self.ctx.factory,
            "/chain.lifecycle.v1.LifecycleReadService/GetAccountFlow",
            req,
            |req, opts| client.get_account_flow_with_options(req, opts),
        )
        .await?
        .into_owned();
        let flow = account_flow_from_get_response(&resp)?;
        crate::codecs::decode::require_echoed_id(
            "GetAccountFlow",
            "flow_id",
            &flow.summary.intent_id,
            flow_id,
        )?;
        Ok(flow)
    }

    /// List the lifecycle flows a chain transaction references, one page at
    /// a time; `limit` 0 asks for 50. A public read, sent unsigned: a client
    /// without an API key can call it.
    pub async fn list_flows_by_tx(
        &self,
        mut req: crate::proto::chain::lifecycle::v1::ListFlowsByTxRequest,
    ) -> crate::errors::Result<crate::models::LifecycleFlowsList> {
        use crate::codecs::decode::flows_by_tx_list_from_proto;
        super::limits::check_limit(
            "lifecycle.list_flows_by_tx",
            req.limit,
            super::limits::LIST_FLOWS_LIMIT_MAX,
        )?;
        if req.limit == 0 {
            req.limit = 50;
        }
        let client = self.connect_client();
        // "/chain.lifecycle.v1.LifecycleReadService/ListFlowsByTx"
        let resp = super::unary::await_public(client.list_flows_by_tx(req))
            .await?
            .into_owned();
        flows_by_tx_list_from_proto(&resp)
    }

    /// Return all matches in the requested page for a transaction lookup.
    ///
    /// A chain transaction can contain multiple bundled lifecycle flows.
    /// Follow `next_page_token` or call [`Self::list_flows_by_tx`] to paginate.
    /// A public read, sent unsigned, like [`Self::list_flows_by_tx`].
    pub async fn get_flow_by_tx(
        &self,
        mut req: crate::proto::chain::lifecycle::v1::ListFlowsByTxRequest,
    ) -> crate::errors::Result<crate::models::LifecycleFlowsList> {
        use crate::codecs::decode::flow_from_get_by_tx_response;
        super::limits::check_limit(
            "lifecycle.get_flow_by_tx",
            req.limit,
            super::limits::LIST_FLOWS_LIMIT_MAX,
        )?;
        if req.limit == 0 {
            req.limit = 50;
        }
        let client = self.connect_client();
        // "/chain.lifecycle.v1.LifecycleReadService/ListFlowsByTx"
        let resp = super::unary::await_public(client.list_flows_by_tx(req))
            .await?
            .into_owned();
        flow_from_get_by_tx_response(&resp)
    }

    /// Subscribe to open lifecycle flow summaries.
    ///
    /// When `account_id` is `Some`, uses that account's private channel, and
    /// an ID that is not one (empty or blank included) is refused; only `None`
    /// subscribes to the public open-flows channel. The private channel needs
    /// `READ_FUNDING_FLOWS`, as listing account flows does; a token refusal
    /// carries that read's error code.
    pub async fn subscribe_open_flows(
        &self,
        account_id: Option<&str>,
    ) -> crate::errors::Result<
        crate::realtime::TypedSubscription<crate::models::LifecycleFlowSummary>,
    > {
        if let Some(account) = account_id {
            let account = super::scope::resolve_account_channel_id(&self.ctx, Some(account))?;
            let channel = format!("private:chain:lifecycle:flows:{account}:proto");
            self.ctx
                .realtime
                .subscribe_proto(&channel, crate::codecs::decode::flow_summary_from_bytes)
                .await
        } else {
            self.ctx
                .realtime
                .subscribe_proto(
                    "public:chain:lifecycle:flows:proto",
                    crate::codecs::decode::flow_summary_from_bytes,
                )
                .await
        }
    }

    /// Subscribe to a single flow's detail updates, each its summary and its
    /// observed steps.
    pub async fn subscribe_flow_detail(
        &self,
        flow_id: &str,
    ) -> crate::errors::Result<crate::realtime::TypedSubscription<crate::models::LifecycleFlowDetail>>
    {
        check_flow_id("subscribe_flow_detail", flow_id)?;
        let channel = format!("public:chain:lifecycle:flow:{flow_id}:proto");
        self.ctx
            .realtime
            .subscribe_proto(&channel, crate::codecs::decode::flow_detail_from_bytes)
            .await
    }
}

#[cfg(feature = "guard")]
impl GuardSignerService {
    /// Read the Guard Signer status. An API key needs
    /// `READ_GUARD_SIGNER_STATUS`, and is refused (`permission_denied`,
    /// `AUTH_API_KEY_ACCESS_DENIED`) for a sub-account another main account
    /// owns, even one shared with the key's main account: read that one with
    /// a key of the owning main account.
    ///
    /// A `subaccount_id` of 0 (unset) takes the configured default
    /// sub-account, as the typed helpers do; a non-zero one is sent unchanged.
    pub async fn get_status(
        &self,
        mut req: crate::proto::chain::guard::v1::GetGuardSignerStatusRequest,
    ) -> crate::errors::Result<Option<crate::models::GuardSignerStatus>> {
        use crate::codecs::decode::status_from_proto;
        req.subaccount_id = super::scope::plain_subaccount(&self.ctx, req.subaccount_id)?;
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/chain.guard.v1.GuardSignerService/GetGuardSignerStatus",
                req,
                |req, opts| client.get_guard_signer_status_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        Ok(status_from_proto(&resp))
    }

    /// A `subaccount_id` of 0 (unset) takes the configured default
    /// sub-account, as the typed helpers do; a non-zero one is sent unchanged.
    pub async fn create_wallet(
        &self,
        mut req: crate::proto::chain::guard::v1::CreateGuardSignerWalletRequest,
    ) -> crate::errors::Result<crate::models::CreateGuardSignerWalletResult> {
        use crate::codecs::decode::create_wallet_from_proto;
        req.subaccount_id = super::scope::plain_subaccount(&self.ctx, req.subaccount_id)?;
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/chain.guard.v1.GuardSignerService/CreateGuardSignerWallet",
                req,
                |req, opts| client.create_guard_signer_wallet_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        Ok(create_wallet_from_proto(&resp))
    }

    /// A `subaccount_id` of 0 (unset) takes the configured default
    /// sub-account, as the typed helpers do; a non-zero one is sent unchanged.
    pub async fn sign_protected_action(
        &self,
        mut req: crate::proto::chain::guard::v1::SignProtectedActionRequest,
    ) -> crate::errors::Result<Option<crate::models::GuardApproval>> {
        use crate::codecs::decode::sign_protected_action_from_proto;
        req.subaccount_id = super::scope::plain_subaccount(&self.ctx, req.subaccount_id)?;
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/chain.guard.v1.GuardSignerService/SignProtectedAction",
                req,
                |req, opts| client.sign_protected_action_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        Ok(sign_protected_action_from_proto(&resp))
    }

    /// A `subaccount_id` of 0 (unset) takes the configured default
    /// sub-account, as the typed helpers do; a non-zero one is sent unchanged.
    pub async fn batch_sign_protected_actions(
        &self,
        mut req: crate::proto::chain::guard::v1::BatchSignProtectedActionsRequest,
    ) -> crate::errors::Result<crate::models::BatchSignProtectedActionsResult> {
        use crate::codecs::decode::batch_sign_from_proto;
        req.subaccount_id = super::scope::plain_subaccount(&self.ctx, req.subaccount_id)?;
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/chain.guard.v1.GuardSignerService/BatchSignProtectedActions",
                req,
                |req, opts| client.batch_sign_protected_actions_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        Ok(batch_sign_from_proto(&resp))
    }

    /// A `subaccount_id` of 0 (unset) takes the configured default
    /// sub-account, as the typed helpers do; a non-zero one is sent unchanged.
    pub async fn rotate_wallet(
        &self,
        mut req: crate::proto::chain::guard::v1::RotateGuardSignerWalletRequest,
    ) -> crate::errors::Result<crate::models::RotateGuardSignerWalletResult> {
        use crate::codecs::decode::rotate_wallet_from_proto;
        req.subaccount_id = super::scope::plain_subaccount(&self.ctx, req.subaccount_id)?;
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/chain.guard.v1.GuardSignerService/RotateGuardSignerWallet",
                req,
                |req, opts| client.rotate_guard_signer_wallet_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        Ok(rotate_wallet_from_proto(&resp))
    }

    /// A `subaccount_id` of 0 (unset) takes the configured default
    /// sub-account, as the typed helpers do; a non-zero one is sent unchanged.
    pub async fn export_wallet(
        &self,
        mut req: crate::proto::chain::guard::v1::ExportGuardSignerWalletRequest,
    ) -> crate::errors::Result<crate::models::ExportGuardSignerWalletResult> {
        use crate::codecs::decode::export_wallet_from_proto;
        req.subaccount_id = super::scope::plain_subaccount(&self.ctx, req.subaccount_id)?;
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/chain.guard.v1.GuardSignerService/ExportGuardSignerWallet",
                req,
                |req, opts| client.export_guard_signer_wallet_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        Ok(export_wallet_from_proto(&resp))
    }
}

impl SocialVerificationService {
    /// Start or restart a social verification (session only). While an
    /// X/Twitter or Discord account is linked, starting again can change it,
    /// so the server also needs enrolled MFA and a fresh step-up proof; the
    /// linked account stays linked until the new verification succeeds. A
    /// change within 30 days of the last one is refused with
    /// `AUTH_SOCIAL_CHANGE_LIMIT_REACHED`, and [`crate::Error::retry_at`]
    /// says when it may succeed.
    ///
    /// `provider` is `"twitter"`, `"discord"` or `"telegram"`, and `method`
    /// `"profile"`, `"channel"` or `"dm"`, or `""` for the server's default,
    /// in any case. Any other provider or method is refused with
    /// `Error::Validation` before sending, never sent as unspecified; so is
    /// any other provider on [`Self::mark_ready`] and [`Self::get`].
    pub async fn start(
        &self,
        provider: &str,
        method: &str,
        handle: &str,
    ) -> crate::errors::Result<crate::models::ApiData> {
        use crate::codecs::decode::api_data_from_proto;
        let req = start_social_request(provider, method, handle)?;
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/auth.v1.SocialVerificationService/StartSocialVerification",
                req,
                |req, opts| client.start_social_verification_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        Ok(api_data_from_proto(&resp))
    }

    pub async fn mark_ready(
        &self,
        provider: &str,
    ) -> crate::errors::Result<crate::models::ApiData> {
        use crate::codecs::decode::api_data_from_proto;
        use crate::proto::auth::v1::SocialVerificationReadyRequest;
        let req = SocialVerificationReadyRequest {
            provider: social_provider_enum(provider)?.into(),
            ..Default::default()
        };
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/auth.v1.SocialVerificationService/SocialVerificationReady",
                req,
                |req, opts| client.social_verification_ready_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        Ok(api_data_from_proto(&resp))
    }

    /// Read the account's social verification for `provider` (`"twitter"`,
    /// `"discord"` or `"telegram"`). An API key needs
    /// `READ_SOCIAL_VERIFICATION` on its policy and a main-account scope, and
    /// receives the link status only (`provider`, `method`, `handle`,
    /// `status`, `verified_at`). A Telegram link waiting for the user to
    /// confirm reads `STATUS_AWAITING_CONFIRMATION`. A verification that
    /// failed with `AUTH_SOCIAL_ACCOUNT_COOLDOWN` or
    /// `AUTH_SOCIAL_CHANGE_LIMIT_REACHED` carries `retryAfter`, the time
    /// from which a new one may succeed; a restarted X/Twitter or Discord
    /// verification keeps the linked account's `providerUserId` and
    /// `verifiedAt` until it succeeds. A linked X/Twitter or Discord account
    /// carries `changeAvailableAt` (UTC) while it is inside its one change or
    /// unlink per 30 days: a change or unlink before then is refused with
    /// `AUTH_SOCIAL_CHANGE_LIMIT_REACHED`, so offer it only from that time;
    /// an API key's read leaves it out. Starting, confirming and
    /// unlinking a verification stay session-only; confirming a Telegram link
    /// also needs a fresh MFA step-up.
    pub async fn get(&self, provider: &str) -> crate::errors::Result<crate::models::ApiData> {
        use crate::codecs::decode::api_data_from_proto;
        use crate::proto::auth::v1::GetSocialVerificationRequest;
        let req = GetSocialVerificationRequest {
            provider: social_provider_enum(provider)?.into(),
            ..Default::default()
        };
        let client = self.connect_client();
        let resp = {
            use super::unary;
            unary::await_auth(
                &self.ctx.factory,
                "/auth.v1.SocialVerificationService/GetSocialVerification",
                req,
                |req, opts| client.get_social_verification_with_options(req, opts),
            )
            .await?
            .into_owned()
        };
        Ok(api_data_from_proto(&resp))
    }
}

fn start_social_request(
    provider: &str,
    method: &str,
    handle: &str,
) -> crate::errors::Result<crate::proto::auth::v1::StartSocialVerificationRequest> {
    use crate::proto::auth::v1::StartSocialVerificationRequest;
    Ok(StartSocialVerificationRequest {
        provider: social_provider_enum(provider)?.into(),
        method: social_method_enum(method)?.into(),
        handle: handle.to_owned(),
        ..Default::default()
    })
}

/// A provider, in any case. Any other value, `""` included, is refused: the
/// unspecified provider names no verification.
fn social_provider_enum(v: &str) -> crate::errors::Result<crate::proto::auth::v1::SocialProvider> {
    use crate::proto::auth::v1::SocialProvider;
    match v.trim().to_ascii_lowercase().as_str() {
        "twitter" => Ok(SocialProvider::TWITTER),
        "discord" => Ok(SocialProvider::DISCORD),
        "telegram" => Ok(SocialProvider::TELEGRAM),
        _ => Err(crate::errors::Error::validation(format!(
            "provider must be twitter, discord or telegram; got {v:?}"
        ))),
    }
}

/// A verification method, in any case; `""` leaves it to the server's
/// default. Any other value is refused, never sent as unspecified.
fn social_method_enum(
    v: &str,
) -> crate::errors::Result<crate::proto::auth::v1::SocialVerificationMethod> {
    use crate::proto::auth::v1::SocialVerificationMethod;
    if v.is_empty() {
        return Ok(SocialVerificationMethod::METHOD_UNSPECIFIED);
    }
    match v.trim().to_ascii_lowercase().as_str() {
        "profile" => Ok(SocialVerificationMethod::METHOD_PROFILE),
        "channel" => Ok(SocialVerificationMethod::METHOD_CHANNEL),
        "dm" => Ok(SocialVerificationMethod::METHOD_DM),
        _ => Err(crate::errors::Error::validation(format!(
            "method must be profile, channel or dm, or empty for the server default; got {v:?}"
        ))),
    }
}

#[cfg(feature = "vip")]
impl VipService {
    pub async fn list_vip_tiers(&self) -> crate::errors::Result<crate::models::VIPTiersList> {
        use crate::codecs::decode::vip_tiers_list_from_proto;
        use crate::proto::vip::v1::ListVIPTiersRequest;
        let req = ListVIPTiersRequest {
            ..Default::default()
        };
        let client = self.connect_client();
        // "/vip.v1.VIPService/ListVIPTiers"
        let resp = super::unary::await_public(client.list_vip_tiers(req))
            .await?
            .into_owned();
        vip_tiers_list_from_proto(&resp)
    }

    /// Read the owning root group's VIP status. An API key needs
    /// `READ_VIP_STATUS` on its policy and a main-account scope; without it
    /// the call is refused with `permission_denied`
    /// (`AUTH_API_KEY_ACCESS_DENIED`).
    pub async fn get_vip_status(&self) -> crate::errors::Result<crate::models::VIPStatus> {
        use super::unary;
        use crate::codecs::decode::vip_status_from_proto;
        use crate::proto::vip::v1::GetVIPStatusRequest;
        let req = GetVIPStatusRequest {
            ..Default::default()
        };
        let client = self.connect_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/vip.v1.VIPService/GetVIPStatus",
            req,
            |req, opts| client.get_vip_status_with_options(req, opts),
        )
        .await?
        .into_owned();
        vip_status_from_proto(&resp)
    }
}

#[cfg(feature = "fees")]
impl FeeService {
    pub async fn get_spot_fee_rates(
        &self,
        subaccount_id: SubAccountScope,
        symbol_id: Vec<u32>,
    ) -> crate::errors::Result<crate::models::SpotFeeRatesList> {
        use super::scope;
        use super::unary;
        use crate::codecs::decode::spot_fee_rates_list_from_proto;
        use crate::proto::fees::v1::GetSpotFeeRatesRequest;
        let req = GetSpotFeeRatesRequest {
            subaccount_id: scope::resolve_subaccount(&self.ctx, subaccount_id)?,
            symbol_id,
            ..Default::default()
        };
        // Rates are labelled with their symbol from the catalogs.
        self.ctx.settle_catalogs().await;
        let client = self.connect_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/fees.v1.FeeService/GetSpotFeeRates",
            req,
            |req, opts| client.get_spot_fee_rates_with_options(req, opts),
        )
        .await?
        .into_owned();
        let mut list = spot_fee_rates_list_from_proto(&resp)?;
        for row in &mut list.fee_rates {
            if row.symbol.is_empty() {
                row.symbol = self.ctx.catalogs.display_symbol(row.symbol_id);
            }
        }
        Ok(list)
    }
}

impl RateLimitService {
    pub async fn get_rate_limit_config(
        &self,
    ) -> crate::errors::Result<crate::models::RateLimitConfig> {
        use crate::codecs::decode::rate_limit_config_from_proto;
        use crate::proto::ratelimit::v1::GetRateLimitConfigRequest;
        let req = GetRateLimitConfigRequest {
            ..Default::default()
        };
        let client = self.connect_client();
        let resp = super::unary::await_public(client.get_rate_limit_config(req))
            .await?
            .into_owned();
        Ok(rate_limit_config_from_proto(&resp))
    }

    pub async fn get_trading_rate_limits(
        &self,
        subaccount_id: SubAccountScope,
    ) -> crate::errors::Result<crate::models::TradingRateLimits> {
        use super::scope;
        use super::unary;
        use crate::codecs::decode::trading_rate_limits_from_proto;
        use crate::proto::ratelimit::v1::GetTradingRateLimitsRequest;
        let req = GetTradingRateLimitsRequest {
            subaccount_id: scope::resolve_subaccount(&self.ctx, subaccount_id)?,
            ..Default::default()
        };
        let client = self.connect_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/ratelimit.v1.RateLimitService/GetTradingRateLimits",
            req,
            |req, opts| client.get_trading_rate_limits_with_options(req, opts),
        )
        .await?
        .into_owned();
        Ok(trading_rate_limits_from_proto(&resp))
    }
}

#[cfg(feature = "transfers")]
/// The error of a batch create the server answered with a failure: always
/// an unknown outcome that this SDK does not retry, whatever it maps to (a
/// rate limit, a typed refusal, an `unavailable` or a reply that breaks the
/// contract included). It keeps the failure's code as mapped (or as the
/// answer names it) and the answer's real status and Retry-After. The batch
/// is only ever sent again under the same idempotency key and legs, which
/// the contract makes safe whether or not it was admitted.
fn batch_create_failure(err: connectrpc::ConnectError, procedure: &str) -> crate::errors::Error {
    use crate::errors::Error;
    let mapped = crate::transport::Factory::map_error(err.clone()).for_procedure(procedure);
    // An abandoned key is the one refusal that proves nothing moved and
    // nothing ever will under the key: it stays the final refusal it maps to,
    // unless a server failure answers it, which proves nothing of a batch.
    // A call that got no answer, such as a refused connection or a deadline
    // that passed before any answer, is already an unknown outcome, and stays
    // the transport error it is. An answered deadline keeps its answer below.
    let server_failure = mapped.answer().is_some_and(|answer| answer.status >= 500);
    if (mapped.is_idempotency_key_abandoned() && !server_failure)
        || matches!(mapped, Error::Transport { answer: None, .. })
    {
        return mapped;
    }
    let mapped_code = match &mapped {
        Error::Api { code, .. }
        | Error::AdmissionUnavailable { code, .. }
        | Error::ApiKeyRejected { code, .. }
        | Error::PermissionDenied { code, .. } => Some(code.clone()),
        Error::RateLimit { code, .. }
        | Error::Server { code, .. }
        | Error::GatewayTimeout { code, .. } => code.clone(),
        other => other.auth_error_code().map(str::to_owned),
    };
    // A structured code (`ERROR_CODE_...`, `AUTH_...`) is kept as mapped; a
    // bare ConnectRPC code name such as `unavailable` gives way to the
    // structured code the answer names, when it names one.
    let structured = |code: &String| code.bytes().any(|b| b.is_ascii_uppercase());
    let code = mapped_code
        .clone()
        .filter(structured)
        .or_else(|| crate::errors::answer_error_code(&err))
        .or_else(|| mapped_code.filter(|code| !code.is_empty()));
    let answer = mapped
        .answer()
        .cloned()
        .or_else(|| crate::errors::answer_meta(&err));
    Error::Server {
        message: mapped.to_string(),
        code,
        answer: answer.map(Box::new),
    }
}

#[cfg(test)]
mod tests {
    use super::internal_transfer_amount_e18;
    use crate::models::CreateInternalTransferParams;
    use crate::types::{AssetAmount, QuantityDomain};

    #[test]
    fn internal_transfer_amount_is_always_exact_e18() {
        let amount =
            AssetAmount::from_scaled(125, Some(2), QuantityDomain::LedgerE18, Some(7)).unwrap();
        let wire =
            internal_transfer_amount_e18(&amount, Some(2), 7, crate::Error::validation).unwrap();
        assert_eq!(
            (u128::from(wire.hi) << 64) | u128::from(wire.lo),
            1_250_000_000_000_000_000
        );

        let inexact =
            AssetAmount::from_scaled(126, Some(19), QuantityDomain::LedgerE18, Some(7)).unwrap();
        assert!(
            internal_transfer_amount_e18(&inexact, Some(19), 7, crate::Error::validation).is_err()
        );
    }

    #[test]
    fn internal_transfer_rejects_missing_amount_scale_before_transport() {
        let amount = AssetAmount::from_scaled(1, None, QuantityDomain::LedgerE18, Some(7)).unwrap();
        let err = internal_transfer_amount_e18(&amount, None, 7, crate::Error::validation)
            .expect_err("missing scale must not silently mean e18");
        assert!(err.to_string().contains("amount scale is required"));
    }

    #[test]
    fn address_book_create_and_update_requests_carry_new_tags() {
        use crate::proto::auth::v1::{
            AddressBookEntryUpdateSpec, AddressBookTagInput, CreateAddressBookEntryRequest,
            UpdateAddressBookEntryRequest,
        };
        use crate::services::AddressBookService;
        use buffa_types::google::protobuf::FieldMask;

        let create = CreateAddressBookEntryRequest {
            label: "vault".into(),
            new_tags: vec![AddressBookTagInput {
                name: "hot".into(),
                color: "#ff00aa".into(),
                ..Default::default()
            }],
            ..Default::default()
        };
        assert_eq!(create.new_tags.len(), 1);
        assert_eq!(create.new_tags[0].name, "hot");

        let update = UpdateAddressBookEntryRequest {
            address_book_entry_id: 7,
            expected_revision: 2,
            entry: AddressBookEntryUpdateSpec {
                new_tags: vec![AddressBookTagInput {
                    name: "cold".into(),
                    ..Default::default()
                }],
                ..Default::default()
            }
            .into(),
            update_mask: FieldMask {
                paths: vec!["new_tags".into()],
                ..Default::default()
            }
            .into(),
            ..Default::default()
        };
        assert_eq!(update.update_mask.as_option().unwrap().paths, ["new_tags"]);
        assert_eq!(update.entry.as_option().unwrap().new_tags[0].name, "cold");
        assert!(update.entry.as_option().unwrap().tag_ids.is_empty());

        let helper = AddressBookService::update_entry_request_with_new_tags(
            7,
            vec![AddressBookTagInput {
                name: "cold".into(),
                ..Default::default()
            }],
            2,
        );
        assert_eq!(helper.address_book_entry_id, 7);
        assert_eq!(helper.expected_revision, 2);
        assert_eq!(helper.update_mask.as_option().unwrap().paths, ["new_tags"]);
        assert_eq!(helper.entry.as_option().unwrap().new_tags[0].name, "cold");
        assert!(helper.entry.as_option().unwrap().tag_ids.is_empty());
    }

    #[test]
    fn social_start_preserves_leading_at_on_handle() {
        let req = super::start_social_request("twitter", "profile", "@alice").unwrap();
        assert_eq!(req.handle, "@alice");
        assert_eq!(
            req.provider.as_known(),
            Some(crate::proto::auth::v1::SocialProvider::TWITTER)
        );
    }

    /// Telegram linking reuses social verification: `"telegram"` names
    /// `SocialProvider::TELEGRAM` on start, ready and get.
    #[test]
    fn social_provider_accepts_telegram() {
        let req = super::start_social_request("Telegram", "", "").unwrap();
        assert_eq!(
            req.provider.as_known(),
            Some(crate::proto::auth::v1::SocialProvider::TELEGRAM)
        );
        assert!(req.handle.is_empty());
    }

    /// A Telegram verification awaiting confirmation reads back with its
    /// status, the Telegram account's display name and numeric user ID, and
    /// the start link, as the contract names them.
    #[test]
    fn telegram_verification_reads_back_its_new_fields() {
        use crate::codecs::decode::api_data_from_proto;
        use crate::proto::auth::v1::{
            GetSocialVerificationResponse, SocialProvider, SocialVerification,
            SocialVerificationStatus, StartSocialVerificationResponse,
        };
        let got = api_data_from_proto(&GetSocialVerificationResponse {
            verification: SocialVerification {
                provider: SocialProvider::TELEGRAM.into(),
                status: SocialVerificationStatus::STATUS_AWAITING_CONFIRMATION.into(),
                display_name: "Alice".into(),
                provider_user_id: "7654321098".into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        });
        let verification = &got.raw["verification"];
        assert_eq!(verification["provider"], "TELEGRAM");
        assert_eq!(verification["status"], "STATUS_AWAITING_CONFIRMATION");
        assert_eq!(verification["displayName"], "Alice");
        assert_eq!(verification["providerUserId"], "7654321098");

        let started = api_data_from_proto(&StartSocialVerificationResponse {
            action_url: "https://t.me/polyester_bot?start=abc".into(),
            ..Default::default()
        });
        assert_eq!(
            started.raw["actionUrl"],
            "https://t.me/polyester_bot?start=abc"
        );
    }

    #[test]
    fn social_start_allows_discord_without_handle() {
        let req = super::start_social_request("discord", "", "").unwrap();
        assert_eq!(
            req.provider.as_known(),
            Some(crate::proto::auth::v1::SocialProvider::DISCORD)
        );
        assert!(req.handle.is_empty());
        assert_eq!(
            req.method.as_known(),
            Some(crate::proto::auth::v1::SocialVerificationMethod::METHOD_UNSPECIFIED)
        );
    }

    #[tokio::test]
    async fn internal_transfer_requires_destination_before_transport() {
        let client = crate::Client::new(crate::Config {
            hydrate_catalogs: false,
            ..Default::default()
        })
        .unwrap();
        let params = CreateInternalTransferParams {
            asset_id: 7,
            quantity: AssetAmount::from_scaled(100, Some(18), QuantityDomain::LedgerE18, Some(7))
                .unwrap(),
            idempotency_key: "missing-destination".into(),
            subaccount_id: crate::models::SubAccountScope::Default,
            destination_account_id: None,
            destination_subaccount_id: None,
            destination_smart_account_address: None,
            quantity_scale: Some(18),
        };

        let err = client
            .internal_transfers
            .create(params.clone())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("requires exactly one"));
        // The request's schema refuses no destination at its oneof.
        assert_eq!(err.auth_error_code(), Some("ERROR_CODE_INVALID_REQUEST"));
        assert_eq!(
            err.violations()
                .iter()
                .map(|v| (v.field_path.as_str(), v.rule_id.as_str()))
                .collect::<Vec<_>>(),
            [("destination", "required")]
        );

        let multiple = CreateInternalTransferParams {
            destination_account_id: Some("2".into()),
            destination_subaccount_id: Some("3".into()),
            idempotency_key: "multiple-destinations".into(),
            ..params.clone()
        };
        let err = client
            .internal_transfers
            .create(multiple)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("requires exactly one"));

        let empty_key = CreateInternalTransferParams {
            destination_account_id: Some("2".into()),
            idempotency_key: " ".into(),
            ..params.clone()
        };
        let err = client
            .internal_transfers
            .create(empty_key)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("non-empty idempotency_key"));

        // An address of only spaces, the only destination, passes the
        // schema; the API's handler trims it to none and refuses it, naming
        // no field.
        let whitespace_destination = CreateInternalTransferParams {
            destination_smart_account_address: Some("   ".into()),
            ..params.clone()
        };
        let err = client
            .internal_transfers
            .create(whitespace_destination)
            .await
            .unwrap_err();
        assert!(
            matches!(
                &err,
                crate::Error::Api { code, message, violations, answer: None, .. }
                    if code == "ERROR_CODE_INVALID_DESTINATION"
                        && message
                            == "destination_smart_account_address is not a valid smart account address"
                        && violations.is_empty()
            ),
            "{err:?}"
        );

        // An empty one, the only destination, is its field's schema mistake.
        let empty_destination = CreateInternalTransferParams {
            destination_smart_account_address: Some(String::new()),
            ..params
        };
        let err = client
            .internal_transfers
            .create(empty_destination)
            .await
            .unwrap_err();
        assert_eq!(err.auth_error_code(), Some("ERROR_CODE_INVALID_REQUEST"));
        assert_eq!(
            err.violations()
                .iter()
                .map(|v| (v.field_path.as_str(), v.rule_id.as_str()))
                .collect::<Vec<_>>(),
            [("destination_smart_account_address", "string.min_len")]
        );
    }
}
