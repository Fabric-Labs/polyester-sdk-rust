//! Daily rewards (`claims.v1.ClaimsService`): today's reward and claim of
//! the authenticated main account, and claiming it.

use super::{ServiceContext, scope, unary};
use crate::codecs::decode::{daily_claim_from_proto, daily_claim_status_from_proto};
use crate::connect::claims::v1::ClaimsServiceClient;
use crate::errors::Result;
use crate::models::{DailyClaim, DailyClaimStatus, SubAccountScope};
use crate::proto::claims::v1::{ClaimDailyRewardRequest, GetDailyClaimStatusRequest};
use crate::transport::SharedTransport;

const GET_DAILY_CLAIM_STATUS: &str = "/claims.v1.ClaimsService/GetDailyClaimStatus";
const CLAIM_DAILY_REWARD: &str = "/claims.v1.ClaimsService/ClaimDailyReward";

/// Daily campaign rewards of the authenticated main account: one claim per
/// UTC calendar day, paid to the main account or to a sub-account it owns.
///
/// Both calls are signed and need an API key scoped to the main account; a
/// key scoped to a sub-account is refused with `permission_denied`.
/// [`Self::get_status`] needs `READ_DAILY_CLAIMS` and [`Self::claim`] needs
/// `CLAIM_DAILY_REWARD` on the key's policy; a key without the permission
/// is refused with `AUTH_API_KEY_ACCESS_DENIED`
/// ([`crate::Error::auth_error_code`]), naming the permission. Other
/// refusals carry a [`crate::errors::claim_codes`] code.
///
/// Neither call is retried by the SDK. A claim is not declared idempotent:
/// the contract returns the existing claim to a repeated claim of the same
/// UTC day, but a claim sent again after the day's reset claims the next
/// day's reward. Retry it yourself, as [`Self::claim`] describes.
#[derive(Clone)]
pub struct DailyClaimsService {
    ctx: ServiceContext,
}

impl DailyClaimsService {
    pub fn new(ctx: ServiceContext) -> Self {
        Self { ctx }
    }

    fn client(&self) -> ClaimsServiceClient<SharedTransport> {
        ClaimsServiceClient::new(
            self.ctx.factory.transport(),
            self.ctx.factory.connect_config(),
        )
    }

    /// Today's reward and claim (`GetDailyClaimStatus`): the state, the
    /// assets and amounts available or already granted, the claim ID and
    /// destination once a claim exists, the campaign, and when the next UTC
    /// day starts. Future rewards are never listed. Needs
    /// `READ_DAILY_CLAIMS` on a main-account key.
    pub async fn get_status(&self) -> Result<DailyClaimStatus> {
        let client = self.client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            GET_DAILY_CLAIM_STATUS,
            GetDailyClaimStatusRequest::default(),
            |req, opts| client.get_daily_claim_status_with_options(req, opts),
        )
        .await
        .map_err(crate::Error::with_claims_origin)?
        .into_owned();
        daily_claim_status_from_proto(&resp)
    }

    /// Claim today's reward (`ClaimDailyReward`): every reward asset is
    /// transferred together, once per UTC day. Needs `CLAIM_DAILY_REWARD` on
    /// a main-account key.
    ///
    /// `destination` names who is paid: `None` the main account, and
    /// `Some(id)` a sub-account the main account owns (a shared sub-account
    /// another main account owns is refused with
    /// [`crate::errors::claim_codes::SUBACCOUNT_NOT_FOUND`]; `Some(0)` with
    /// [`crate::Error::Validation`] before anything is sent). The client's
    /// [`crate::Config::default_sub_account_id`] is never applied: this is a
    /// main-account operation. The destination is fixed when today's claim
    /// is created.
    ///
    /// The contract reads: "retries return the same claim". A claim sent
    /// again the same UTC day, with any destination, returns today's claim
    /// and its original destination and pays nothing more. The SDK never
    /// sends it again by itself, because a claim sent after the day's
    /// reset claims the next day's reward. When the outcome is unknown, a
    /// timeout or [`crate::errors::claim_codes::CLAIM_OUTCOME_UNKNOWN`]
    /// ([`crate::Error::claim_id`] names the claim) included, read
    /// [`Self::get_status`] first. Claiming again is safe only on the same
    /// UTC day: after the reset it claims the next day's reward.
    pub async fn claim(&self, destination: Option<u64>) -> Result<DailyClaim> {
        // Only a named sub-account is resolved (and 0 refused); omitted is
        // always the main account, never the configured default.
        let subaccount_id = match destination {
            None => 0,
            Some(id) => scope::resolve_subaccount(&self.ctx, SubAccountScope::Id(id))?.unwrap_or(0),
        };
        let req = ClaimDailyRewardRequest {
            subaccount_id,
            ..Default::default()
        };
        let client = self.client();
        let resp = unary::await_auth(&self.ctx.factory, CLAIM_DAILY_REWARD, req, |req, opts| {
            client.claim_daily_reward_with_options(req, opts)
        })
        .await
        .map_err(crate::Error::with_claims_origin)?
        .into_owned();
        daily_claim_from_proto(&resp)
    }
}
