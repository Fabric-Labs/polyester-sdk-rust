//! Daily reward models (`claims.v1.ClaimsService`).
//!
//! Every amount is exact: an [`AssetAmount`] at the 18-decimal ledger scale,
//! decoded from the contract's `U128` without a float.

use crate::types::AssetAmount;
use buffa_types::google::protobuf::Timestamp;

/// The state of today's claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DailyClaimState {
    /// Today's reward is available to claim.
    Available,
    /// Today's claim is being processed. Claiming again returns the same
    /// claim.
    Processing,
    /// Today's reward was claimed successfully.
    Claimed,
    /// No reward is active for the current UTC day.
    Unavailable,
    /// Today's claim is recorded but its payout is delayed. It is retried
    /// and paid automatically; [`DailyClaimStatus::payout_delay_reason`]
    /// gives the cause.
    PayoutDelayed,
    /// A value this SDK does not know, kept as its number.
    Unknown(i32),
}

/// How often each root account may claim from a campaign.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DailyClaimPolicy {
    /// One claim per root account per UTC calendar day.
    UtcDaily,
    /// A value this SDK does not know, kept as its number.
    Unknown(i32),
}

/// The campaign a reward or claim belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DailyClaimCampaign {
    /// Stable campaign ID. Never empty.
    pub campaign_id: String,
    /// Campaign name. An existing claim keeps the name that applied when it
    /// was created.
    pub name: String,
    /// Campaign description. An existing claim keeps the description that
    /// applied when it was created.
    pub description: String,
    /// `None` when the server sends no policy.
    pub claim_policy: Option<DailyClaimPolicy>,
}

/// One asset and amount a reward offers or a claim granted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DailyClaimReward {
    /// Numeric asset ID.
    pub asset_id: u32,
    /// Asset code, such as `USDT`.
    pub asset_code: String,
    /// The amount, exact at 18 decimals.
    pub amount: AssetAmount,
}

/// The transfer a claim created for one reward asset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DailyClaimTransfer {
    /// Numeric asset ID.
    pub asset_id: u32,
    /// Transfer ID: `xfr_` and the base58 of the unsigned 128-bit ID.
    pub transfer_id: String,
}

/// Today's reward and claim, from
/// [`crate::services::DailyClaimsService::get_status`].
#[derive(Debug, Clone, PartialEq)]
pub struct DailyClaimStatus {
    /// The state of today's claim; `None` when the server sends none.
    pub state: Option<DailyClaimState>,
    /// Start of the next UTC calendar day, when the next reward can be
    /// claimed.
    pub reset_at: Option<Timestamp>,
    /// The assets and amounts available or already granted today. Future
    /// rewards are never listed.
    pub rewards: Vec<DailyClaimReward>,
    /// Today's claim ID; `None` until a claim has been created.
    pub claim_id: Option<String>,
    /// The campaign of today's reward or claim; `None` when no campaign
    /// applies.
    pub campaign: Option<DailyClaimCampaign>,
    /// The sub-account (`acc_` ID) that receives today's claimed reward;
    /// `None` when no claim was created yet or the reward is paid to the
    /// main account.
    pub subaccount_id: Option<String>,
    /// Why the payout of today's claim is delayed, as a `claims.v1.ErrorCode`
    /// name: [`crate::errors::claim_codes::CLAIM_TEMPORARILY_UNAVAILABLE`] or
    /// [`crate::errors::claim_codes::CLAIM_PAYOUT_UNAVAILABLE`] (payouts of
    /// the campaign are paused), `UNKNOWN_ERROR_CODE(<n>)` for a code this
    /// SDK does not know. Set only while the state is
    /// [`DailyClaimState::PayoutDelayed`].
    pub payout_delay_reason: Option<String>,
}

/// Today's claim, from [`crate::services::DailyClaimsService::claim`].
#[derive(Debug, Clone, PartialEq)]
pub struct DailyClaim {
    /// Claim ID. Never empty; the same on every claim of the same UTC day.
    pub claim_id: String,
    /// The claim's state; `None` when the server sends none.
    pub state: Option<DailyClaimState>,
    /// When the claim completed; `None` while it is processing.
    pub claimed_at: Option<Timestamp>,
    /// The assets and amounts the claim granted. They do not change after
    /// the claim is created.
    pub rewards: Vec<DailyClaimReward>,
    /// The transfer created for each reward asset; empty while the claim is
    /// processing.
    pub transfers: Vec<DailyClaimTransfer>,
    /// Start of the next UTC calendar day, when the next reward can be
    /// claimed.
    pub reset_at: Option<Timestamp>,
    /// The claim's campaign, with the name and description that applied
    /// when the claim was created.
    pub campaign: Option<DailyClaimCampaign>,
    /// The sub-account (`acc_` ID) that receives the reward; `None` when it
    /// is paid to the main account. Fixed when the claim is created.
    pub subaccount_id: Option<String>,
}
