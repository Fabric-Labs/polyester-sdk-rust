//! Daily reward decoders (`claims.v1.ClaimsService`).

use super::common::require_str_id;
use super::dust::e18_amount;
use crate::errors::{Result, known_or_unknown_code};
use crate::models::{
    DailyClaim, DailyClaimCampaign, DailyClaimPolicy, DailyClaimReward, DailyClaimState,
    DailyClaimStatus, DailyClaimTransfer,
};
use crate::proto::claims::v1::{
    ClaimCampaign, ClaimDailyRewardResponse, ClaimPolicy, DailyClaimReward as ProtoReward,
    DailyClaimState as ProtoState, DailyClaimTransfer as ProtoTransfer, ErrorCode,
    GetDailyClaimStatusResponse,
};
use crate::public_id::{self as pid, IdKind, fields::claims_v1 as f};
use buffa::Enumeration;

const GET_STATUS: &str = "GetDailyClaimStatus";
const CLAIM: &str = "ClaimDailyReward";

fn claim_state(value: &buffa::EnumValue<ProtoState>) -> Option<DailyClaimState> {
    Some(match value.as_known() {
        Some(ProtoState::CLAIM_UNSPECIFIED) => return None,
        Some(ProtoState::CLAIM_AVAILABLE) => DailyClaimState::Available,
        Some(ProtoState::CLAIM_PROCESSING) => DailyClaimState::Processing,
        Some(ProtoState::CLAIM_CLAIMED) => DailyClaimState::Claimed,
        Some(ProtoState::CLAIM_UNAVAILABLE) => DailyClaimState::Unavailable,
        Some(ProtoState::CLAIM_PAYOUT_DELAYED) => DailyClaimState::PayoutDelayed,
        None => DailyClaimState::Unknown(value.to_i32()),
    })
}

fn claim_policy(value: &buffa::EnumValue<ClaimPolicy>) -> Option<DailyClaimPolicy> {
    Some(match value.as_known() {
        Some(ClaimPolicy::POLICY_UNSPECIFIED) => return None,
        Some(ClaimPolicy::UTC_DAILY) => DailyClaimPolicy::UtcDaily,
        None => DailyClaimPolicy::Unknown(value.to_i32()),
    })
}

fn campaign(operation: &str, msg: Option<&ClaimCampaign>) -> Result<Option<DailyClaimCampaign>> {
    let Some(msg) = msg else {
        return Ok(None);
    };
    require_str_id(operation, "campaign.campaign_id", &msg.campaign_id)?;
    Ok(Some(DailyClaimCampaign {
        campaign_id: msg.campaign_id.clone(),
        name: msg.name.clone(),
        description: msg.description.clone(),
        claim_policy: claim_policy(&msg.claim_policy),
    }))
}

fn reward(operation: &str, msg: &ProtoReward) -> Result<DailyClaimReward> {
    Ok(DailyClaimReward {
        asset_id: msg.asset_id,
        asset_code: msg.asset_code.clone(),
        amount: e18_amount(
            operation,
            "rewards.amount_e18",
            msg.amount_e18.as_option(),
            Some(msg.asset_id),
        )?,
    })
}

fn rewards(operation: &str, msgs: &[ProtoReward]) -> Result<Vec<DailyClaimReward>> {
    msgs.iter().map(|r| reward(operation, r)).collect()
}

/// A transfer the claim created, refused without its transfer ID: the
/// decimal "0" is written as nothing, and is none either.
fn transfer(msg: &ProtoTransfer) -> Result<DailyClaimTransfer> {
    let transfer_id = pid::decimal_text(f::daily_claim_transfer::TRANSFER_ID, &msg.transfer_id);
    require_str_id(CLAIM, "transfers.transfer_id", &transfer_id)?;
    Ok(DailyClaimTransfer {
        asset_id: msg.asset_id,
        transfer_id,
    })
}

/// 0 means the main account.
fn destination(kind: IdKind, subaccount_id: u64) -> Option<String> {
    pid::optional_text(kind, Some(subaccount_id))
}

fn error_code_label(value: &buffa::EnumValue<ErrorCode>) -> Option<String> {
    (value.to_i32() != 0)
        .then(|| known_or_unknown_code(value.as_known().map(|c| c.proto_name()), value.to_i32()))
}

/// Today's reward and claim status.
pub fn daily_claim_status_from_proto(
    msg: &GetDailyClaimStatusResponse,
) -> Result<DailyClaimStatus> {
    Ok(DailyClaimStatus {
        state: claim_state(&msg.state),
        reset_at: msg.reset_at.as_option().cloned(),
        rewards: rewards(GET_STATUS, &msg.rewards)?,
        claim_id: msg.claim_id.clone().filter(|id| !id.is_empty()),
        campaign: campaign(GET_STATUS, msg.campaign.as_option())?,
        subaccount_id: destination(
            f::get_daily_claim_status_response::SUBACCOUNT_ID,
            msg.subaccount_id,
        ),
        payout_delay_reason: error_code_label(&msg.payout_delay_reason),
    })
}

/// Today's claim. A reply without its claim ID breaks the contract: the
/// claim may have been created, so it is refused rather than returned
/// without one.
pub fn daily_claim_from_proto(msg: &ClaimDailyRewardResponse) -> Result<DailyClaim> {
    require_str_id(CLAIM, "claim_id", &msg.claim_id)?;
    Ok(DailyClaim {
        claim_id: msg.claim_id.clone(),
        state: claim_state(&msg.state),
        claimed_at: msg.claimed_at.as_option().cloned(),
        rewards: rewards(CLAIM, &msg.rewards)?,
        transfers: msg.transfers.iter().map(transfer).collect::<Result<_>>()?,
        reset_at: msg.reset_at.as_option().cloned(),
        campaign: campaign(CLAIM, msg.campaign.as_option())?,
        subaccount_id: destination(
            f::claim_daily_reward_response::SUBACCOUNT_ID,
            msg.subaccount_id,
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::errors::Error;
    use crate::proto::polyester::r#type::v1::U128;

    fn status(state: ProtoState) -> GetDailyClaimStatusResponse {
        GetDailyClaimStatusResponse {
            state: state.into(),
            ..Default::default()
        }
    }

    #[test]
    fn states_decode_by_name_and_keep_unknown_numbers() {
        for (proto, want) in [
            (ProtoState::CLAIM_UNSPECIFIED, None),
            (
                ProtoState::CLAIM_AVAILABLE,
                Some(DailyClaimState::Available),
            ),
            (
                ProtoState::CLAIM_PROCESSING,
                Some(DailyClaimState::Processing),
            ),
            (ProtoState::CLAIM_CLAIMED, Some(DailyClaimState::Claimed)),
            (
                ProtoState::CLAIM_UNAVAILABLE,
                Some(DailyClaimState::Unavailable),
            ),
            (
                ProtoState::CLAIM_PAYOUT_DELAYED,
                Some(DailyClaimState::PayoutDelayed),
            ),
        ] {
            assert_eq!(
                daily_claim_status_from_proto(&status(proto)).unwrap().state,
                want,
                "{proto:?}"
            );
        }
        let future = GetDailyClaimStatusResponse {
            state: buffa::EnumValue::from(99),
            payout_delay_reason: buffa::EnumValue::from(77),
            ..Default::default()
        };
        let decoded = daily_claim_status_from_proto(&future).unwrap();
        assert_eq!(decoded.state, Some(DailyClaimState::Unknown(99)));
        assert_eq!(
            decoded.payout_delay_reason.as_deref(),
            Some("UNKNOWN_ERROR_CODE(77)")
        );
    }

    #[test]
    fn an_empty_status_reads_as_no_claim_paid_to_the_main_account() {
        let decoded =
            daily_claim_status_from_proto(&GetDailyClaimStatusResponse::default()).unwrap();
        assert_eq!(decoded.claim_id, None);
        let empty_id = GetDailyClaimStatusResponse {
            claim_id: Some(String::new()),
            ..Default::default()
        };
        assert_eq!(
            daily_claim_status_from_proto(&empty_id).unwrap().claim_id,
            None
        );
        let paid = GetDailyClaimStatusResponse {
            claim_id: Some("c1".into()),
            ..Default::default()
        };
        assert_eq!(
            daily_claim_status_from_proto(&paid)
                .unwrap()
                .claim_id
                .as_deref(),
            Some("c1")
        );
        assert_eq!(decoded.subaccount_id, None);
        assert_eq!(decoded.campaign, None);
        assert_eq!(decoded.payout_delay_reason, None);
        assert!(decoded.rewards.is_empty());
    }

    #[test]
    fn a_claim_without_its_id_breaks_the_contract() {
        let err = daily_claim_from_proto(&ClaimDailyRewardResponse::default()).unwrap_err();
        assert!(matches!(err, Error::ResponseContract { .. }), "{err:?}");
        let err = daily_claim_from_proto(&ClaimDailyRewardResponse {
            claim_id: "c1".into(),
            campaign: ClaimCampaign::default().into(),
            ..Default::default()
        })
        .unwrap_err();
        assert!(matches!(err, Error::ResponseContract { .. }), "{err:?}");
    }

    #[test]
    fn an_amount_past_i128_breaks_the_contract() {
        let err = daily_claim_status_from_proto(&GetDailyClaimStatusResponse {
            rewards: vec![ProtoReward {
                asset_id: 1,
                amount_e18: U128 {
                    hi: u64::MAX,
                    lo: u64::MAX,
                    ..Default::default()
                }
                .into(),
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap_err();
        assert!(matches!(err, Error::ResponseContract { .. }), "{err:?}");
    }
}
