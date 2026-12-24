use super::ServiceContext;
use super::held_rule::{HeldRule, Place, Stage};
use super::scope;
use super::unary;
#[cfg(feature = "zipper")]
use crate::codecs::decode::deposit_withdraw_config_from_proto;
#[cfg(feature = "deposit")]
use crate::codecs::decode::{create_deposit_address_from_proto, deposit_addresses_list_from_proto};
#[cfg(feature = "withdraw")]
use crate::codecs::decode::{
    wallet_balances_from_proto, withdraw_destination_validation_from_proto,
    withdraw_intent_from_proto, withdraw_intent_from_wallet_proto,
};
use crate::codecs::scalars::{LEDGER_SCALE, i128_to_u128, u128_to_proto};
#[cfg(feature = "deposit")]
use crate::connect::chain::deposit::v1::DepositAddressServiceClient;
#[cfg(feature = "withdraw")]
use crate::connect::chain::withdraw::v1::WithdrawServiceClient;
use crate::connect::chain::zipper::v1::ZipperServiceClient;
use crate::errors::{Error, Result, withdraw_codes};
use crate::models::SubAccountScope;
use crate::models::ZippedAssetSupplyBatch;
use crate::models::{
    CreateApiKeyTradingWithdrawParams, CreateTradingWithdrawParams,
    CreateWalletTradingWithdrawParams, DepositAddress, DepositAddressesList, DepositWithdrawConfig,
    WalletBalances, WithdrawDestinationValidation, WithdrawIntentResult,
};
#[cfg(feature = "deposit")]
use crate::proto::chain::deposit::v1::{CreateDepositAddressRequest, ListDepositAddressesRequest};
#[cfg(feature = "withdraw")]
use crate::proto::chain::withdraw::v1::{
    CreateTradingWithdrawRequest, CreateWalletTradingWithdrawRequest, GetWalletBalancesRequest,
    TradingWithdrawAction, TradingWithdrawIntentPayload, ValidateWithdrawDestinationRequest,
};
use crate::proto::chain::zipper::v1::GetDepositWithdrawConfigRequest;
use crate::types::{AssetAmount, QuantityDomain, resolve_positive_asset_amount};
use buffa::Message;

#[cfg(feature = "withdraw")]
#[cfg_attr(docsrs, doc(cfg(feature = "withdraw")))]
/// Generate a cryptographically random withdrawal idempotency key.
///
/// Generate this once per logical withdrawal, persist it with the signed
/// payload, and reuse it unchanged for every retry.
pub fn new_trading_withdraw_idempotency_key() -> Result<String> {
    let mut random = [0_u8; 16];
    getrandom::fill(&mut random)
        .map_err(|err| Error::transport(format!("secure randomness unavailable: {err}")))?;
    Ok(format!("wd-{}", hex::encode(random)))
}

#[cfg(feature = "withdraw")]
#[cfg_attr(docsrs, doc(cfg(feature = "withdraw")))]
/// Generate a cryptographically random, non-zero withdrawal nonce.
///
/// Generate and persist this alongside the idempotency key before signing the
/// payload. The SDK never changes it during submission or retry.
pub fn new_trading_withdraw_nonce() -> Result<u128> {
    for _ in 0..2 {
        let mut random = [0_u8; 16];
        getrandom::fill(&mut random)
            .map_err(|err| Error::transport(format!("secure randomness unavailable: {err}")))?;
        let nonce = u128::from_be_bytes(random);
        if nonce != 0 {
            return Ok(nonce);
        }
    }
    Err(Error::transport(
        "secure random source returned a zero withdrawal nonce twice",
    ))
}

#[cfg(feature = "withdraw")]
struct EncodeWithdrawPayload<'a> {
    action: TradingWithdrawAction,
    asset_id: u32,
    amount: &'a AssetAmount,
    amount_scale: Option<u32>,
    idempotency_key: String,
    destination_chain_id: u64,
    destination_address: String,
    /// `None` when a payload signed by the caller names none.
    deadline_ts_sec: Option<u64>,
    nonce: u128,
}

#[cfg(feature = "withdraw")]
/// Where the withdraw API refuses each mistake. Its request schema checks
/// the payload's fields in declaration order, then `payload_signature`. Its
/// handler then decodes a wallet withdraw's sub-account, checks the
/// destination chain, the amount and the nonce, verifies the signature and
/// checks the destination address.
mod place {
    use super::{Place, Stage};

    /// The payload's field numbered `field`.
    pub(super) const fn payload(field: usize) -> Place {
        (Stage::Schema, (1, field, 0))
    }
    /// A wallet withdraw's `signer_wallet`, the request's field 3.
    pub(super) const SIGNER_WALLET: Place = (Stage::Schema, (3, 0, 0));
    /// `payload_signature`: field 2 of an API-key withdraw, 4 of a wallet
    /// one, after the payload and, on a wallet withdraw, `signer_wallet`.
    pub(super) const SIGNATURE: Place = (Stage::Schema, (4, 0, 0));
    pub(super) const SUB_ACCOUNT: Place = (Stage::Handler, (0, 0, 0));
    pub(super) const CHAIN: Place = (Stage::Handler, (1, 0, 0));
    pub(super) const AMOUNT: Place = (Stage::Handler, (2, 0, 0));
    pub(super) const NONCE: Place = (Stage::Handler, (3, 0, 0));
    pub(super) const ADDRESS: Place = (Stage::Handler, (4, 0, 0));
}

#[cfg(feature = "withdraw")]
const SIGNATURE_MISSING: &str = "payload_signature is required for trading withdraw";
#[cfg(feature = "withdraw")]
const ADDRESS_MISSING: &str = "destination_address is required for external-chain withdraw";

#[cfg(feature = "withdraw")]
/// A mistake the withdraw API's request schema refuses:
/// `ERROR_CODE_INVALID_REQUEST` with the field's violation, whose message is
/// `detail`, the API's text for the rule.
fn schema_refusal(message: &str, path: &str, rule_id: &str, detail: impl Into<String>) -> Error {
    super::violation_text::refusal(
        withdraw_codes::INVALID_REQUEST,
        path,
        rule_id,
        message,
        detail,
    )
}

#[cfg(feature = "withdraw")]
/// The message of the refusal of a wallet withdraw's `signer_wallet` that
/// breaks the contract's pattern, worded as the Go and Python SDKs word it.
/// Its violation carries the API's own text for the rule, protovalidate's
/// "does not match regex pattern `^0x[0-9a-fA-F]{40}$`".
const SIGNER_WALLET_MISMATCH: &str = "signer_wallet must match ^0x[0-9a-fA-F]{40}$";

#[cfg(feature = "withdraw")]
/// Whether `wallet` matches the contract's pattern on a wallet withdraw's
/// `signer_wallet`, `^0x[0-9a-fA-F]{40}$`: `0x` and exactly 40 hex digits,
/// in either case, with nothing after them, a newline included.
fn is_signer_wallet(wallet: &str) -> bool {
    wallet.len() == 42
        && wallet.starts_with("0x")
        && wallet[2..].bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(feature = "withdraw")]
/// The refusal held, if any.
fn refuse(mut held: HeldRule) -> Result<()> {
    held.take_refusal().map_or(Ok(()), Err)
}

#[cfg(feature = "withdraw")]
/// Refuse a prepared request the withdraw API would refuse, for the first
/// mistake it meets: its schema (the payload's fields, then the signature;
/// `ERROR_CODE_INVALID_REQUEST` with the field's violation), then its
/// handler (the destination chain, the amount, the nonce), then a signature
/// that is not 64 bytes, which it refuses when it verifies it, then an
/// external destination address.
fn validate_prepared(request: &CreateTradingWithdrawRequest) -> Result<()> {
    const ASSET: &str = "prepared withdraw request has invalid asset_id or amount_e18";
    const SEAL: &str = "prepared withdraw request is missing deadline, nonce, or idempotency_key";
    const ACTION: &str = "prepared withdraw request has unknown action";
    const EXTERNAL: &str = "prepared external withdraw is missing destination chain or address";
    let Some(payload) = request.payload.as_option() else {
        return Err(schema_refusal(
            "prepared withdraw request is missing payload",
            "payload",
            "required",
            super::violation_text::VALUE_REQUIRED,
        ));
    };
    let zero = |value: &crate::proto::polyester::r#type::v1::U128| value.hi == 0 && value.lo == 0;
    let action = payload.action.as_known();
    let external = action == Some(TradingWithdrawAction::ToExternalChain);
    let refusal = if payload.action.to_i32() == 0 {
        schema_refusal(
            ACTION,
            "payload.action",
            "required",
            super::violation_text::VALUE_REQUIRED,
        )
    } else if action.is_none() {
        schema_refusal(
            ACTION,
            "payload.action",
            "enum.defined_only",
            super::violation_text::DEFINED_ONLY,
        )
    } else if payload.asset_id == 0 {
        schema_refusal(
            ASSET,
            "payload.asset_id",
            "uint32.gt",
            super::violation_text::greater_than(0),
        )
    } else if payload.amount_e18.as_option().is_none() {
        schema_refusal(
            ASSET,
            "payload.amount_e18",
            "required",
            super::violation_text::VALUE_REQUIRED,
        )
    } else if payload.deadline_ts_sec == 0 {
        schema_refusal(
            SEAL,
            "payload.deadline_ts_sec",
            "uint64.gt",
            super::violation_text::greater_than(0),
        )
    } else if payload.nonce.as_option().is_none() {
        schema_refusal(
            SEAL,
            "payload.nonce",
            "required",
            super::violation_text::VALUE_REQUIRED,
        )
    } else if payload.idempotency_key.is_empty() {
        schema_refusal(
            SEAL,
            "payload.idempotency_key",
            "string.min_len",
            super::violation_text::min_len(1),
        )
    } else if request.payload_signature.is_empty() {
        schema_refusal(
            "prepared withdraw request is missing payload_signature",
            "payload_signature",
            "bytes.min_len",
            super::violation_text::min_bytes(1),
        )
    } else if !external && payload.destination_chain_id != 0 {
        Error::code_refusal(
            withdraw_codes::INVALID_DESTINATION_CHAIN,
            "prepared funding withdraw has destination_chain_id",
        )
    } else if external && payload.destination_chain_id == 0 {
        Error::code_refusal(withdraw_codes::INVALID_DESTINATION_CHAIN, EXTERNAL)
    } else if payload.amount_e18.as_option().is_some_and(zero) {
        Error::code_refusal(withdraw_codes::INVALID_AMOUNT, ASSET)
    } else if payload.nonce.as_option().is_some_and(zero) {
        Error::code_refusal(withdraw_codes::INVALID_REQUEST, SEAL)
    } else if request.payload_signature.len() != 64 {
        Error::validation("prepared withdraw request has invalid payload_signature length")
    } else if external && payload.destination_address.is_empty() {
        Error::code_refusal(withdraw_codes::INVALID_DESTINATION_ADDRESS, EXTERNAL)
    } else {
        return Ok(());
    };
    Err(refusal)
}

#[cfg(feature = "withdraw")]
#[cfg_attr(docsrs, doc(cfg(feature = "withdraw")))]
/// Exact API-key signed withdraw request prepared for durable persistence and retry.
#[derive(Clone)]
pub struct PreparedTradingWithdraw {
    request: CreateTradingWithdrawRequest,
}

#[cfg(feature = "withdraw")]
impl std::fmt::Debug for PreparedTradingWithdraw {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedTradingWithdraw")
            .field("payload", &self.request.payload.as_option())
            .field("payload_signature", &"<redacted>")
            .finish()
    }
}

#[cfg(feature = "withdraw")]
impl PreparedTradingWithdraw {
    /// Restore a prepared request previously persisted with [`Self::request_bytes`].
    ///
    /// Bytes that do not decode are refused with [`Error::Validation`]. A
    /// request the withdraw API would refuse is refused as it answers the
    /// first mistake it meets, an [`Error::Api`] with no answer: a mistake of
    /// its schema (no payload, an unspecified or undefined action, an
    /// `asset_id` of 0, no amount, a `deadline_ts_sec` of 0, no nonce, an
    /// empty idempotency key, no signature) is `ERROR_CODE_INVALID_REQUEST`
    /// with the field's violation; then a funding withdraw that names a
    /// chain or an external one with a chain of 0,
    /// `ERROR_CODE_INVALID_DESTINATION_CHAIN`; an amount of 0,
    /// `ERROR_CODE_INVALID_AMOUNT`; a nonce of 0,
    /// `ERROR_CODE_INVALID_REQUEST`; a signature that is not 64 bytes,
    /// [`Error::Validation`]; and an external withdraw with no destination
    /// address, `ERROR_CODE_INVALID_DESTINATION_ADDRESS`.
    pub fn from_request_bytes(bytes: &[u8]) -> Result<Self> {
        let request = CreateTradingWithdrawRequest::decode_from_slice(bytes)
            .map_err(|err| Error::validation(format!("invalid prepared withdraw bytes: {err}")))?;
        validate_prepared(&request)?;
        Ok(Self { request })
    }

    pub fn payload(&self) -> &TradingWithdrawIntentPayload {
        self.request
            .payload
            .as_option()
            .expect("prepared withdraw always has a payload")
    }

    pub fn payload_signature(&self) -> &[u8] {
        &self.request.payload_signature
    }

    /// Exact deterministic protobuf bytes covered by `payload_signature`.
    pub fn deterministic_payload_bytes(&self) -> Vec<u8> {
        self.payload().encode_to_vec()
    }

    /// Canonical bytes to persist before first submission and reuse on retries.
    pub fn request_bytes(&self) -> Vec<u8> {
        self.request.encode_to_vec()
    }
}

#[cfg(feature = "deposit")]
#[cfg_attr(docsrs, doc(cfg(feature = "deposit")))]
#[derive(Clone)]
pub struct DepositService {
    ctx: ServiceContext,
}

#[cfg(feature = "deposit")]
impl DepositService {
    pub fn new(ctx: ServiceContext) -> Self {
        Self { ctx }
    }

    /// List the deposit addresses of the configured default sub-account, as
    /// [`Self::create_address`] creates them there, or of the main account
    /// when none is configured. An API key needs `READ_DEPOSIT_ADDRESSES` on
    /// its API-key policy.
    pub async fn list_addresses(
        &self,
        subaccount_id: SubAccountScope,
    ) -> Result<DepositAddressesList> {
        let client = DepositAddressServiceClient::new(
            self.ctx.factory.transport(),
            self.ctx.factory.connect_config(),
        );
        let req = ListDepositAddressesRequest {
            subaccount_id: scope::resolve_subaccount(&self.ctx, subaccount_id)?.unwrap_or(0),
            ..Default::default()
        };
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/chain.deposit.v1.DepositAddressService/ListDepositAddresses",
            req,
            |req, opts| client.list_deposit_addresses_with_options(req, opts),
        )
        .await?
        .into_owned();
        deposit_addresses_list_from_proto(&resp)
    }

    /// A `subaccount_id` of 0 (unset) takes the configured default
    /// sub-account, as the typed helpers do; a non-zero one is sent unchanged.
    /// `chain_id` is required: 0 is refused with [`Error::Validation`] before
    /// sending, by the contract's `uint32.gt = 0` rule on it.
    /// An API key needs `CREATE_DEPOSIT_ADDRESS` on its API-key policy.
    pub async fn create_address(
        &self,
        mut req: CreateDepositAddressRequest,
    ) -> Result<DepositAddress> {
        if req.chain_id == 0 {
            return Err(Error::validation(
                "chain_id is required to create a deposit address",
            ));
        }
        req.subaccount_id = scope::plain_subaccount(&self.ctx, req.subaccount_id)?;
        let client = DepositAddressServiceClient::new(
            self.ctx.factory.transport(),
            self.ctx.factory.connect_config(),
        );
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/chain.deposit.v1.DepositAddressService/CreateDepositAddress",
            req,
            |req, opts| client.create_deposit_address_with_options(req, opts),
        )
        .await?
        .into_owned();
        create_deposit_address_from_proto(&resp)
    }
}

#[cfg(feature = "withdraw")]
#[cfg_attr(docsrs, doc(cfg(feature = "withdraw")))]
#[derive(Clone)]
pub struct WithdrawService {
    ctx: ServiceContext,
}

#[cfg(feature = "withdraw")]
impl WithdrawService {
    pub fn new(ctx: ServiceContext) -> Self {
        Self { ctx }
    }

    pub(crate) fn connect_client(
        &self,
    ) -> WithdrawServiceClient<crate::transport::SharedTransport> {
        WithdrawServiceClient::new(
            self.ctx.factory.transport(),
            self.ctx.factory.connect_config(),
        )
    }

    /// The payload `opts` names, with each mistake the withdraw API would
    /// refuse held in `held` where the API meets it: one of the payload's
    /// schema (`asset_id`, `deadline_ts_sec`, `idempotency_key`;
    /// `ERROR_CODE_INVALID_REQUEST` with the field's violation) or an amount
    /// that cannot be put on the wire, at its field; then one of the
    /// handler: an external-chain `destination_chain_id` of 0, or a funding
    /// one that names a chain (`ERROR_CODE_INVALID_DESTINATION_CHAIN`), an
    /// amount of 0
    /// (`ERROR_CODE_INVALID_AMOUNT`), a nonce of 0
    /// (`ERROR_CODE_INVALID_REQUEST`).
    fn encode_payload(
        opts: EncodeWithdrawPayload<'_>,
        held: &mut HeldRule,
    ) -> TradingWithdrawIntentPayload {
        if opts.asset_id == 0 {
            held.hold_at(
                place::payload(2),
                schema_refusal(
                    "asset_id is required",
                    "payload.asset_id",
                    "uint32.gt",
                    super::violation_text::greater_than(0),
                ),
            );
        }
        let mut payload = TradingWithdrawIntentPayload {
            action: opts.action.into(),
            asset_id: opts.asset_id,
            destination_chain_id: opts.destination_chain_id,
            destination_address: opts.destination_address,
            deadline_ts_sec: opts.deadline_ts_sec.unwrap_or_default(),
            ..Default::default()
        };
        let mut not_positive = false;
        let amount = resolve_positive_asset_amount(
            opts.amount,
            opts.amount_scale,
            LEDGER_SCALE,
            QuantityDomain::LedgerE18,
            Some(opts.asset_id),
            |message| {
                not_positive = true;
                Error::code_refusal(withdraw_codes::INVALID_AMOUNT, message)
            },
        )
        .and_then(i128_to_u128);
        match amount {
            Ok(amount) => *payload.amount_e18.get_or_insert_default() = amount,
            Err(err) if not_positive => held.hold_at(place::AMOUNT, err),
            Err(err) => held.hold_at(place::payload(4), err),
        }
        match opts.deadline_ts_sec {
            None => held.hold_at(
                place::payload(5),
                schema_refusal(
                    "deadline_ts_sec is required when payload_signature is precomputed",
                    "payload.deadline_ts_sec",
                    "uint64.gt",
                    super::violation_text::greater_than(0),
                ),
            ),
            Some(0) => held.hold_at(
                place::payload(5),
                schema_refusal(
                    "deadline_ts_sec must be non-zero",
                    "payload.deadline_ts_sec",
                    "uint64.gt",
                    super::violation_text::greater_than(0),
                ),
            ),
            Some(_) => {}
        }
        if opts.nonce == 0 {
            held.hold_at(
                place::NONCE,
                Error::code_refusal(withdraw_codes::INVALID_REQUEST, "nonce must be non-zero"),
            );
        }
        *payload.nonce.get_or_insert_default() = u128_to_proto(opts.nonce);
        // Signed exactly as given, never trimmed: the contract only requires
        // a non-empty key (`min_len: 1`).
        if opts.idempotency_key.is_empty() {
            held.hold_at(
                place::payload(8),
                schema_refusal(
                    "idempotency_key is required",
                    "payload.idempotency_key",
                    "string.min_len",
                    super::violation_text::min_len(1),
                ),
            );
        }
        // After the fields' own rules, in field order: a string that holds
        // NUL is refused.
        for (field, path, value) in [
            (
                7,
                "payload.destination_address",
                payload.destination_address.as_str(),
            ),
            (8, "payload.idempotency_key", opts.idempotency_key.as_str()),
        ] {
            if let Some(err) =
                super::violation_text::nul_refusal(withdraw_codes::INVALID_REQUEST, path, value)
            {
                held.hold_at(place::payload(field), err);
            }
        }
        payload.idempotency_key = opts.idempotency_key;
        let external = opts.action == TradingWithdrawAction::ToExternalChain;
        if external && opts.destination_chain_id == 0 {
            held.hold_at(
                place::CHAIN,
                Error::code_refusal(
                    withdraw_codes::INVALID_DESTINATION_CHAIN,
                    "destination_chain_id is required for external-chain withdraw",
                ),
            );
        } else if !external && opts.destination_chain_id != 0 {
            // Refused, never sent and never dropped: the payload is signed
            // as given.
            held.hold_at(
                place::CHAIN,
                Error::code_refusal(
                    withdraw_codes::INVALID_DESTINATION_CHAIN,
                    "a to_funding withdraw names no destination_chain_id",
                ),
            );
        }
        payload
    }

    /// The request of a withdraw signed by the caller, refused as the API
    /// refuses it: the payload's schema, then the signature, then its
    /// handler's checks, then an external destination address.
    fn signed_request(
        action: TradingWithdrawAction,
        params: CreateTradingWithdrawParams,
        destination_chain_id: u64,
    ) -> Result<CreateTradingWithdrawRequest> {
        let mut held = HeldRule::default();
        if action == TradingWithdrawAction::ToExternalChain && params.destination_address.is_empty()
        {
            held.hold_at(
                place::ADDRESS,
                Error::code_refusal(withdraw_codes::INVALID_DESTINATION_ADDRESS, ADDRESS_MISSING),
            );
        }
        if params.payload_signature.is_empty() {
            held.hold_at(
                place::SIGNATURE,
                schema_refusal(
                    SIGNATURE_MISSING,
                    "payload_signature",
                    "bytes.min_len",
                    super::violation_text::min_bytes(1),
                ),
            );
        }
        let payload = Self::encode_payload(
            EncodeWithdrawPayload {
                action,
                asset_id: params.asset_id,
                amount: &params.amount,
                amount_scale: params.amount_scale,
                idempotency_key: params.idempotency_key,
                destination_chain_id,
                destination_address: params.destination_address,
                deadline_ts_sec: params.deadline_ts_sec,
                nonce: params.nonce,
            },
            &mut held,
        );
        refuse(held)?;
        let mut req = CreateTradingWithdrawRequest {
            payload_signature: params.payload_signature,
            ..Default::default()
        };
        *req.payload.get_or_insert_default() = payload;
        Ok(req)
    }

    fn default_deadline_ts_sec() -> Result<u64> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| Error::validation("system clock is before UNIX_EPOCH"))?
            .as_secs();
        now.checked_add(5 * 60)
            .ok_or_else(|| Error::validation("withdraw deadline overflow"))
    }

    fn prepare_api_key(
        &self,
        action: TradingWithdrawAction,
        params: CreateApiKeyTradingWithdrawParams,
        destination_chain_id: u64,
    ) -> Result<PreparedTradingWithdraw> {
        let deadline_ts_sec = match params.deadline_ts_sec {
            Some(deadline) => deadline,
            None => Self::default_deadline_ts_sec()?,
        };
        let nonce = match params.nonce {
            Some(nonce) => nonce,
            None => new_trading_withdraw_nonce()?,
        };
        let mut held = HeldRule::default();
        if action == TradingWithdrawAction::ToExternalChain
            && params.destination_address.trim().is_empty()
        {
            held.hold_at(
                place::ADDRESS,
                Error::code_refusal(withdraw_codes::INVALID_DESTINATION_ADDRESS, ADDRESS_MISSING),
            );
        }
        let payload = Self::encode_payload(
            EncodeWithdrawPayload {
                action,
                asset_id: params.asset_id,
                amount: &params.amount,
                amount_scale: params.amount_scale,
                idempotency_key: params.idempotency_key,
                destination_chain_id,
                destination_address: params.destination_address,
                deadline_ts_sec: Some(deadline_ts_sec),
                nonce,
            },
            &mut held,
        );
        refuse(held)?;
        let payload_signature = self
            .ctx
            .factory
            .require_credentials()?
            .sign_payload(&payload.encode_to_vec());
        let mut request = CreateTradingWithdrawRequest {
            payload_signature,
            ..Default::default()
        };
        *request.payload.get_or_insert_default() = payload;
        Ok(PreparedTradingWithdraw { request })
    }

    /// Build and API-key sign a complete Trading-to-Funding payload.
    ///
    /// Persist the returned value before submission and reuse it unchanged
    /// after an outcome-unknown transport error.
    pub fn prepare_api_key_to_funding(
        &self,
        params: CreateApiKeyTradingWithdrawParams,
    ) -> Result<PreparedTradingWithdraw> {
        self.prepare_api_key(TradingWithdrawAction::ToFunding, params, 0)
    }

    /// Build and API-key sign a complete Trading-to-external-chain payload.
    pub fn prepare_api_key_to_external_chain(
        &self,
        params: CreateApiKeyTradingWithdrawParams,
        destination_chain_id: u64,
    ) -> Result<PreparedTradingWithdraw> {
        self.prepare_api_key(
            TradingWithdrawAction::ToExternalChain,
            params,
            destination_chain_id,
        )
    }

    /// Submit an already prepared request without rebuilding signed fields.
    ///
    /// While [`Error::mutation_outcome_unknown`] is true of the answer
    /// (`ERROR_CODE_CONFLICT` and `ERROR_CODE_SUPPLY_UNAVAILABLE` among
    /// others), submit the same prepared request again: its idempotency key
    /// returns the withdrawal an earlier attempt made. Never prepare a new
    /// one for it.
    pub async fn submit_prepared(
        &self,
        prepared: &PreparedTradingWithdraw,
    ) -> Result<WithdrawIntentResult> {
        self.create_trading_withdraw(prepared.request.clone()).await
    }

    /// Build, API-key sign, and submit a Trading-to-Funding payload unchanged.
    pub async fn create_api_key_to_funding(
        &self,
        params: CreateApiKeyTradingWithdrawParams,
    ) -> Result<WithdrawIntentResult> {
        let prepared = self.prepare_api_key_to_funding(params)?;
        self.submit_prepared(&prepared).await
    }

    /// Build, API-key sign, and submit a Trading-to-external-chain payload unchanged.
    pub async fn create_api_key_to_external_chain(
        &self,
        params: CreateApiKeyTradingWithdrawParams,
        destination_chain_id: u64,
    ) -> Result<WithdrawIntentResult> {
        let prepared = self.prepare_api_key_to_external_chain(params, destination_chain_id)?;
        self.submit_prepared(&prepared).await
    }

    /// The zTokens the account's smart account wallet holds on Polyester
    /// Chain, read live: for example the refund of a withdrawal Zipper
    /// rejected, which comes back to the wallet less its kept fee. Reads the
    /// configured default sub-account, or the root account without one, unless
    /// `subaccount_id` names another. An API key needs `READ_BALANCES`. A
    /// failed chain read is a retryable `unavailable`; an account without a
    /// wallet is refused with `failed_precondition`
    /// (`SOURCE_SMART_ACCOUNT_UNAVAILABLE`).
    pub async fn get_wallet_balances(
        &self,
        subaccount_id: SubAccountScope,
    ) -> Result<WalletBalances> {
        let req = GetWalletBalancesRequest {
            subaccount_id: scope::resolve_subaccount(&self.ctx, subaccount_id)?.unwrap_or(0),
            ..Default::default()
        };
        let client = self.connect_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/chain.withdraw.v1.WithdrawService/GetWalletBalances",
            req,
            |req, opts| client.get_wallet_balances_with_options(req, opts),
        )
        .await?
        .into_owned();
        wallet_balances_from_proto(&resp)
    }

    /// Check one external-chain destination without creating a withdraw.
    ///
    /// Use for form feedback before Trading → external submission; create RPCs
    /// remain authoritative. It moves no value: an API key needs
    /// `READ_WITHDRAW_VALIDATION` on its policy (`EXTERNAL_WITHDRAW` alone no
    /// longer opens it), and is refused with `permission_denied` and the
    /// withdraw code `ERROR_CODE_PERMISSION_DENIED` without it.
    ///
    /// `destination_chain_id`, like every withdrawal's, is the Polyester chain
    /// ID ([`crate::models::ZipperChainConfig::chain_id`] from the deposit and
    /// withdraw config), not the network's `native_chain_id`: a native ID
    /// answers `valid: false` with `UNSUPPORTED_CHAIN`, and a withdrawal that
    /// names one is refused with
    /// [`crate::errors::withdraw_codes::INVALID_DESTINATION_CHAIN`].
    ///
    /// A `destination_chain_id` of 0 or an empty `destination_address` is
    /// refused before sending as the request's schema refuses it,
    /// `ERROR_CODE_INVALID_REQUEST` with the field's violation, the chain
    /// first. A blank address is refused with [`Error::Validation`].
    pub async fn validate_destination(
        &self,
        destination_chain_id: u64,
        destination_address: impl Into<String>,
    ) -> Result<WithdrawDestinationValidation> {
        if destination_chain_id == 0 {
            return Err(schema_refusal(
                "destination_chain_id must be non-zero",
                "destination_chain_id",
                "uint64.gt",
                super::violation_text::greater_than(0),
            ));
        }
        let destination_address = destination_address.into();
        if destination_address.is_empty() {
            return Err(schema_refusal(
                "destination_address is required",
                "destination_address",
                "string.min_len",
                super::violation_text::min_len(1),
            ));
        }
        if let Some(err) = super::violation_text::nul_refusal(
            withdraw_codes::INVALID_REQUEST,
            "destination_address",
            &destination_address,
        ) {
            return Err(err);
        }
        if destination_address.trim().is_empty() {
            return Err(Error::validation("destination_address is required"));
        }
        let req = ValidateWithdrawDestinationRequest {
            destination_chain_id,
            destination_address,
            ..Default::default()
        };
        let client = self.connect_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/chain.withdraw.v1.WithdrawService/ValidateWithdrawDestination",
            req,
            |req, opts| client.validate_withdraw_destination_with_options(req, opts),
        )
        .await?
        .into_owned();
        Ok(withdraw_destination_validation_from_proto(&resp))
    }

    /// Withdraw from trading to funding. Amount must be an [`crate::types::AssetAmount`].
    pub async fn create_to_funding(
        &self,
        params: CreateTradingWithdrawParams,
    ) -> Result<WithdrawIntentResult> {
        let req = Self::signed_request(TradingWithdrawAction::ToFunding, params, 0)?;
        self.create_trading_withdraw(req).await
    }

    /// Withdraw from trading to an external chain. Amount must be an [`AssetAmount`].
    pub async fn create_to_external_chain(
        &self,
        params: CreateTradingWithdrawParams,
        destination_chain_id: u64,
    ) -> Result<WithdrawIntentResult> {
        let req = Self::signed_request(
            TradingWithdrawAction::ToExternalChain,
            params,
            destination_chain_id,
        )?;
        self.create_trading_withdraw(req).await
    }

    async fn create_trading_withdraw(
        &self,
        req: CreateTradingWithdrawRequest,
    ) -> Result<WithdrawIntentResult> {
        let client = self.connect_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/chain.withdraw.v1.WithdrawService/CreateTradingWithdraw",
            req,
            |req, opts| client.create_trading_withdraw_with_options(req, opts),
        )
        .await?
        .into_owned();
        withdraw_intent_from_proto(&resp)
    }

    /// Wallet-signed trading withdraw. Amount must be an [`AssetAmount`].
    ///
    /// `signer_wallet` is the wallet that signed, matching
    /// `^0x[0-9a-fA-F]{40}$`; any other is refused before sending as the
    /// request's schema refuses it, `ERROR_CODE_INVALID_REQUEST` with the
    /// message `signer_wallet must match ^0x[0-9a-fA-F]{40}$` and the
    /// violation `signer_wallet` / `string.pattern`, whose message is the
    /// API's own, ``does not match regex pattern `^0x[0-9a-fA-F]{40}$` ``,
    /// after the payload's own fields and before `payload_signature` and
    /// every check of the API's handler.
    pub async fn create_wallet_trading_withdraw(
        &self,
        params: CreateWalletTradingWithdrawParams,
    ) -> Result<WithdrawIntentResult> {
        // A label the contract has no action for cannot be put on the wire.
        // The payload's action is the request's first field, so the label is
        // refused first.
        let action = match params
            .action
            .to_ascii_lowercase()
            .replace('-', "_")
            .as_str()
        {
            "to_funding" => TradingWithdrawAction::ToFunding,
            "to_external_chain" => TradingWithdrawAction::ToExternalChain,
            _ => {
                return Err(Error::validation(format!(
                    "unknown trading withdraw action: {}",
                    params.action
                )));
            }
        };
        let mut held = HeldRule::default();
        // The API decodes the sub-account in its handler, before it reads
        // the payload.
        let subaccount_id = scope::resolve_handler_subaccount(
            &self.ctx,
            params.subaccount_id,
            withdraw_codes::INVALID_SUBACCOUNT_ID,
        )
        .unwrap_or_else(|err| {
            held.hold_at(place::SUB_ACCOUNT, err);
            0
        });
        if !is_signer_wallet(&params.signer_wallet) {
            held.hold_at(
                place::SIGNER_WALLET,
                schema_refusal(
                    SIGNER_WALLET_MISMATCH,
                    "signer_wallet",
                    "string.pattern",
                    super::violation_text::pattern(super::violation_text::WALLET_PATTERN),
                ),
            );
        }
        if params.payload_signature.is_empty() {
            held.hold_at(
                place::SIGNATURE,
                schema_refusal(
                    SIGNATURE_MISSING,
                    "payload_signature",
                    "bytes.min_len",
                    super::violation_text::min_bytes(1),
                ),
            );
        }
        let payload = Self::encode_payload(
            EncodeWithdrawPayload {
                action,
                asset_id: params.asset_id,
                amount: &params.amount,
                amount_scale: params.amount_scale,
                idempotency_key: params.idempotency_key,
                destination_chain_id: params.destination_chain_id,
                destination_address: params.destination_address,
                deadline_ts_sec: params.deadline_ts_sec,
                nonce: params.nonce,
            },
            &mut held,
        );
        refuse(held)?;
        let mut req = CreateWalletTradingWithdrawRequest {
            signer_wallet: params.signer_wallet,
            payload_signature: params.payload_signature,
            subaccount_id,
            ..Default::default()
        };
        *req.payload.get_or_insert_default() = payload;
        let client = self.connect_client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/chain.withdraw.v1.WithdrawService/CreateWalletTradingWithdraw",
            req,
            |req, opts| client.create_wallet_trading_withdraw_with_options(req, opts),
        )
        .await?
        .into_owned();
        withdraw_intent_from_wallet_proto(&resp)
    }
}

#[cfg(feature = "zipper")]
#[cfg_attr(docsrs, doc(cfg(feature = "zipper")))]
#[derive(Clone)]
pub struct ZipperService {
    ctx: ServiceContext,
}

#[cfg(feature = "zipper")]
impl ZipperService {
    pub fn new(ctx: ServiceContext) -> Self {
        Self { ctx }
    }

    pub async fn get_deposit_withdraw_config(&self) -> Result<DepositWithdrawConfig> {
        let client = ZipperServiceClient::new(
            self.ctx.factory.transport(),
            self.ctx.factory.connect_config(),
        );
        let resp = unary::await_public(
            client.get_deposit_withdraw_config(GetDepositWithdrawConfigRequest::default()),
        )
        .await?
        .into_owned();
        deposit_withdraw_config_from_proto(&resp)
    }

    /// Subscribe to zipped-asset supply updates.
    ///
    /// When `patch_catalog` is true, each batch updates
    /// [`crate::catalogs::Manager::patch_zipper_supply`] (`zipped_asset_id` → supply string).
    pub async fn subscribe_zipped_asset_supply(
        &self,
        patch_catalog: bool,
    ) -> Result<crate::realtime::TypedSubscription<ZippedAssetSupplyBatch>> {
        // Each update is decoded with its asset's catalog quantity scale.
        self.ctx.wait_for_funding_catalog().await?;
        let catalogs = self.ctx.catalogs.clone();
        self.ctx
            .realtime
            .subscribe_proto("public:chain:zipped-asset:supply:proto", move |payload| {
                let batch =
                    crate::codecs::decode::zipped_asset_supply_batch_from_bytes(payload, |id| {
                        catalogs.quantity_scale_for_zipped_asset_id(id)
                    })?;
                if patch_catalog {
                    catalogs.patch_zipper_supply(&batch.updates);
                }
                Ok(batch)
            })
            .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use buffa::Message;

    /// The payload `opts` names, or the refusal of its first mistake.
    fn encode_checked(opts: EncodeWithdrawPayload<'_>) -> Result<TradingWithdrawIntentPayload> {
        let mut held = HeldRule::default();
        let payload = WithdrawService::encode_payload(opts, &mut held);
        refuse(held).map(|()| payload)
    }

    fn encode(amount: &AssetAmount) -> Result<TradingWithdrawIntentPayload> {
        encode_checked(EncodeWithdrawPayload {
            action: TradingWithdrawAction::ToFunding,
            asset_id: 7,
            amount,
            amount_scale: Some(18),
            idempotency_key: "withdraw-equivalence".into(),
            destination_chain_id: 0,
            destination_address: String::new(),
            deadline_ts_sec: Some(1_800_000_000),
            nonce: 42,
        })
    }

    #[test]
    fn decimal_and_scaled_withdraw_amount_encode_identically() {
        let decimal =
            AssetAmount::from_decimal_str("0.5", 18, QuantityDomain::LedgerE18, Some(7)).unwrap();
        let scaled = AssetAmount::from_scaled(
            500_000_000_000_000_000,
            Some(18),
            QuantityDomain::LedgerE18,
            Some(7),
        )
        .unwrap();

        assert_eq!(
            encode(&decimal).unwrap().encode_to_vec(),
            encode(&scaled).unwrap().encode_to_vec()
        );
    }

    #[test]
    fn withdraw_rejects_wrong_amount_domain() {
        let amount =
            AssetAmount::from_scaled(100, Some(18), QuantityDomain::Asset, Some(7)).unwrap();
        assert!(encode(&amount).is_err());
    }

    #[test]
    fn withdraw_rejects_missing_amount_scale_before_transport() {
        let amount = AssetAmount::from_scaled(1, None, QuantityDomain::LedgerE18, Some(7)).unwrap();
        let err = encode_checked(EncodeWithdrawPayload {
            action: TradingWithdrawAction::ToFunding,
            asset_id: 7,
            amount: &amount,
            amount_scale: None,
            idempotency_key: "missing-scale".into(),
            destination_chain_id: 0,
            destination_address: String::new(),
            deadline_ts_sec: Some(1_800_000_000),
            nonce: 42,
        })
        .expect_err("missing scale must not silently mean e18");
        assert!(err.to_string().contains("amount scale is required"));
    }

    #[tokio::test]
    async fn withdraw_rejects_missing_signature_before_transport() {
        let client = crate::Client::new(crate::Config {
            hydrate_catalogs: false,
            ..Default::default()
        })
        .unwrap();
        let params = CreateTradingWithdrawParams {
            asset_id: 7,
            amount: AssetAmount::from_scaled(100, Some(18), QuantityDomain::LedgerE18, Some(7))
                .unwrap(),
            payload_signature: Vec::new(),
            destination_address: String::new(),
            idempotency_key: "missing-signature".into(),
            amount_scale: Some(18),
            deadline_ts_sec: Some(1_800_000_000),
            nonce: 42,
        };
        let err = client.withdraw.create_to_funding(params).await.unwrap_err();
        assert!(err.to_string().contains("payload_signature"));
    }

    fn encode_with_key(key: &str) -> Result<TradingWithdrawIntentPayload> {
        let amount =
            AssetAmount::from_scaled(100, Some(18), QuantityDomain::LedgerE18, Some(7)).unwrap();
        encode_checked(EncodeWithdrawPayload {
            action: TradingWithdrawAction::ToFunding,
            asset_id: 7,
            amount: &amount,
            amount_scale: Some(18),
            idempotency_key: key.into(),
            destination_chain_id: 0,
            destination_address: String::new(),
            deadline_ts_sec: Some(1_800_000_000),
            nonce: 42,
        })
    }

    /// The contract's only rule on the key is `min_len: 1`: an empty key is
    /// refused, and any other key is signed exactly as given, never trimmed.
    #[test]
    fn withdraw_rejects_empty_idempotency_key() {
        let err = encode_with_key("").unwrap_err();
        assert!(err.to_string().contains("idempotency_key"));
        for key in [" wd-x ", "wd-x", "  ", "\t", "é"] {
            let payload = encode_with_key(key).unwrap_or_else(|e| panic!("{key:?}: {e}"));
            assert_eq!(payload.idempotency_key, key);
        }
    }

    #[test]
    fn withdraw_rejects_zero_nonce() {
        let amount =
            AssetAmount::from_scaled(100, Some(18), QuantityDomain::LedgerE18, Some(7)).unwrap();
        let err = encode_checked(EncodeWithdrawPayload {
            action: TradingWithdrawAction::ToFunding,
            asset_id: 7,
            amount: &amount,
            amount_scale: Some(18),
            idempotency_key: "stable-withdraw".into(),
            destination_chain_id: 0,
            destination_address: String::new(),
            deadline_ts_sec: Some(1_800_000_000),
            nonce: 0,
        })
        .unwrap_err();
        assert!(err.to_string().contains("nonce"));
    }

    #[test]
    fn withdrawal_generators_return_explicit_unique_values() {
        let first_key = new_trading_withdraw_idempotency_key().unwrap();
        let second_key = new_trading_withdraw_idempotency_key().unwrap();
        assert!(first_key.starts_with("wd-"));
        assert_eq!(first_key.len(), 35);
        assert_ne!(first_key, second_key);
        assert_ne!(new_trading_withdraw_nonce().unwrap(), 0);
    }

    fn signing_client(seed_hex: &str) -> crate::Client {
        crate::Client::new(crate::Config {
            api_key_id: Some("withdraw-test-key".into()),
            api_private_key: Some(seed_hex.into()),
            hydrate_catalogs: false,
            ..Default::default()
        })
        .unwrap()
    }

    fn api_key_params(amount: AssetAmount) -> CreateApiKeyTradingWithdrawParams {
        CreateApiKeyTradingWithdrawParams {
            asset_id: 7,
            amount,
            destination_address: String::new(),
            idempotency_key: "prepared-withdraw".into(),
            amount_scale: Some(2),
            deadline_ts_sec: Some(1_800_000_000),
            nonce: Some(42),
        }
    }

    #[test]
    fn prepared_api_key_withdraw_retains_deadline_rescales_e18_and_signs_exact_bytes() {
        use ed25519_dalek::{Signature, Verifier, VerifyingKey};

        let seed = [7_u8; 32];
        let client = signing_client(&hex::encode(seed));
        let amount =
            AssetAmount::from_scaled(125, Some(2), QuantityDomain::LedgerE18, Some(7)).unwrap();
        let prepared = client
            .withdraw
            .prepare_api_key_to_funding(api_key_params(amount))
            .unwrap();
        let payload = prepared.payload();

        assert_eq!(payload.deadline_ts_sec, 1_800_000_000);
        let amount = payload.amount_e18.as_option().unwrap();
        assert_eq!(
            (u128::from(amount.hi) << 64) | u128::from(amount.lo),
            1_250_000_000_000_000_000
        );
        let verifying_key = VerifyingKey::from(&ed25519_dalek::SigningKey::from_bytes(&seed));
        let signature = Signature::from_slice(prepared.payload_signature()).unwrap();
        verifying_key
            .verify(&prepared.deterministic_payload_bytes(), &signature)
            .unwrap();
        let restored =
            PreparedTradingWithdraw::from_request_bytes(&prepared.request_bytes()).unwrap();
        assert_eq!(restored.request_bytes(), prepared.request_bytes());

        let identical = client
            .withdraw
            .prepare_api_key_to_funding(api_key_params(
                AssetAmount::from_scaled(125, Some(2), QuantityDomain::LedgerE18, Some(7)).unwrap(),
            ))
            .unwrap();
        assert_eq!(
            prepared.deterministic_payload_bytes(),
            identical.deterministic_payload_bytes()
        );
        assert_eq!(prepared.payload_signature(), identical.payload_signature());
    }

    #[tokio::test]
    async fn precomputed_signature_path_rejects_missing_deadline() {
        let client = crate::Client::new(crate::Config {
            hydrate_catalogs: false,
            ..Default::default()
        })
        .unwrap();
        let err = client
            .withdraw
            .create_to_funding(CreateTradingWithdrawParams {
                asset_id: 7,
                amount: AssetAmount::from_scaled(1, Some(18), QuantityDomain::LedgerE18, Some(7))
                    .unwrap(),
                payload_signature: vec![1],
                destination_address: String::new(),
                idempotency_key: "missing-deadline".into(),
                amount_scale: Some(18),
                deadline_ts_sec: None,
                nonce: 42,
            })
            .await
            .unwrap_err();
        assert_eq!(err.auth_error_code(), Some(withdraw_codes::INVALID_REQUEST));
        assert_eq!(err.violations()[0].field_path, "payload.deadline_ts_sec");
        assert!(err.to_string().contains("deadline_ts_sec"));
    }

    #[tokio::test]
    async fn validate_destination_rejects_missing_inputs_before_transport() {
        let client = crate::Client::new(crate::Config {
            hydrate_catalogs: false,
            ..Default::default()
        })
        .unwrap();
        let chain_err = client
            .withdraw
            .validate_destination(0, "0xabc")
            .await
            .unwrap_err();
        assert_eq!(
            chain_err.auth_error_code(),
            Some(withdraw_codes::INVALID_REQUEST)
        );
        assert!(chain_err.to_string().contains("destination_chain_id"));
        let address_err = client
            .withdraw
            .validate_destination(6, "  ")
            .await
            .unwrap_err();
        assert!(matches!(address_err, Error::Validation(_)));
        assert!(address_err.to_string().contains("destination_address"));
    }

    #[tokio::test]
    async fn wallet_withdraw_rejects_unknown_action_as_validation() {
        let client = crate::Client::new(crate::Config {
            hydrate_catalogs: false,
            ..Default::default()
        })
        .unwrap();
        let err = client
            .withdraw
            .create_wallet_trading_withdraw(CreateWalletTradingWithdrawParams {
                action: "future_action".into(),
                asset_id: 7,
                amount: AssetAmount::from_scaled(1, Some(18), QuantityDomain::LedgerE18, Some(7))
                    .unwrap(),
                idempotency_key: "unknown-action".into(),
                payload_signature: vec![1],
                signer_wallet: "0x1".into(),
                destination_chain_id: 0,
                destination_address: String::new(),
                subaccount_id: SubAccountScope::Default,
                amount_scale: Some(18),
                deadline_ts_sec: Some(1_800_000_000),
                nonce: 42,
            })
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Validation(_)));
        assert!(err.to_string().contains("unknown trading withdraw action"));
    }
}
