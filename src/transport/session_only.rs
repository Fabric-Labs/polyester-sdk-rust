//! The methods the API accepts only from a user's interactive session token.
//!
//! The contract publishes them with `(polyester.api.authentication_methods)`
//! = `SESSION_TOKEN` alone, and the server refuses an API key on each with
//! HTTP 403 and `AUTH_SESSION_KIND_NOT_ALLOWED`, doing nothing. This SDK
//! authenticates only with an account API key (`Config` takes no session
//! token), so a session-only method can never succeed through it: it refuses
//! them before signing or sending anything, with the error that answer maps
//! to. The list is the `session` rows of `testdata/rpc_auth.tsv`, which a
//! guard test holds it to; `scripts/gen_rpc_auth.py` writes the table from
//! the contract.

use crate::errors::{Error, Result};

/// Every session-only procedure of the contract this SDK is built on, sorted.
pub(crate) const SESSION_ONLY_PROCEDURES: &[&str] = &[
    "/ai.v1.AssistantService/CancelRun",
    "/ai.v1.AssistantService/CompleteAssistantKeys",
    "/ai.v1.AssistantService/DecideApproval",
    "/ai.v1.AssistantService/DeleteMemory",
    "/ai.v1.AssistantService/DeleteModelKey",
    "/ai.v1.AssistantService/GetMessageImage",
    "/ai.v1.AssistantService/GetModelKey",
    "/ai.v1.AssistantService/GetTelegramApprovalLimits",
    "/ai.v1.AssistantService/GetUsage",
    "/ai.v1.AssistantService/ListAssistantKeys",
    "/ai.v1.AssistantService/ListConversations",
    "/ai.v1.AssistantService/ListMemories",
    "/ai.v1.AssistantService/ListMessages",
    "/ai.v1.AssistantService/PrepareAssistantKeys",
    "/ai.v1.AssistantService/SendMessage",
    "/ai.v1.AssistantService/SetModelKey",
    "/ai.v1.AssistantService/SetTelegramApprovalLimits",
    "/ai.v1.AssistantService/SubmitUiToolResult",
    "/ai.v1.AssistantService/WatchRun",
    "/auth.v1.AddressBookService/CopyAddressBookEntry",
    "/auth.v1.AddressBookService/CreateAddressBookEntry",
    "/auth.v1.AddressBookService/CreateAddressBookTag",
    "/auth.v1.AddressBookService/DeleteAddressBookEntry",
    "/auth.v1.AddressBookService/DeleteAddressBookTag",
    "/auth.v1.AddressBookService/UpdateAddressBookEntry",
    "/auth.v1.AddressBookService/UpdateAddressBookTag",
    "/auth.v1.ApiKeyService/DeleteAssistantKeys",
    "/auth.v1.ApiKeyService/EndStrategyBotAccess",
    "/auth.v1.ApiKeyService/ListAssistantKeys",
    "/auth.v1.ApiKeyService/SetAssistantKeys",
    "/auth.v1.ApiKeyService/SetStrategyBotAccess",
    "/auth.v1.AuthService/AcceptTerms",
    "/auth.v1.ConnectedAppService/ApproveAppConnectionRequest",
    "/auth.v1.ConnectedAppService/DenyAppConnectionRequest",
    "/auth.v1.ConnectedAppService/GetAppConnectionRequest",
    "/auth.v1.ConnectedAppService/ListConnectedApps",
    "/auth.v1.ConnectedAppService/RevokeConnectedApp",
    "/auth.v1.MFAService/BeginMFAChallenge",
    "/auth.v1.MFAService/BeginPasskeyEnrollment",
    "/auth.v1.MFAService/BeginTOTPEnrollment",
    "/auth.v1.MFAService/ClaimFreshStepUp",
    "/auth.v1.MFAService/ConsumeFreshStepUp",
    "/auth.v1.MFAService/DeleteMFAFactor",
    "/auth.v1.MFAService/FinishPasskeyChallenge",
    "/auth.v1.MFAService/FinishPasskeyEnrollment",
    "/auth.v1.MFAService/FinishTOTPEnrollment",
    "/auth.v1.MFAService/ListMFAFactors",
    "/auth.v1.MFAService/RegenerateRecoveryCodes",
    "/auth.v1.MFAService/ReleaseFreshStepUp",
    "/auth.v1.MFAService/UpdateMFAFactor",
    "/auth.v1.MFAService/VerifyRecoveryCodeChallenge",
    "/auth.v1.MFAService/VerifyTOTPChallenge",
    "/auth.v1.PolicyService/CreateApiPolicy",
    "/auth.v1.PolicyService/CreateSubaccountPolicy",
    "/auth.v1.PolicyService/DeleteApiPolicy",
    "/auth.v1.PolicyService/DeleteSubaccountPolicy",
    "/auth.v1.PolicyService/UpdateApiPolicy",
    "/auth.v1.ProfileService/ClaimGeneratedUsername",
    "/auth.v1.ProfileService/GenerateUsernameOptions",
    "/auth.v1.ProfileService/UpdateProfile",
    "/auth.v1.SocialVerificationService/ConfirmSocialVerification",
    "/auth.v1.SocialVerificationService/SocialVerificationReady",
    "/auth.v1.SocialVerificationService/StartSocialVerification",
    "/auth.v1.SocialVerificationService/UnlinkSocialAccount",
    "/auth.v1.SubaccountService/CreateSubaccount",
    "/auth.v1.SubaccountService/CreateSubaccountChallenge",
    "/auth.v1.SubaccountService/InviteSubaccountMember",
    "/auth.v1.SubaccountService/RemoveSubaccountMember",
    "/auth.v1.SubaccountService/RespondSubaccountInvite",
    "/auth.v1.SubaccountService/SetSubaccountMemberMFARequirement",
    "/auth.v1.SubaccountService/UpdateSubaccount",
    "/auth.v1.SubaccountService/UpdateSubaccountMemberRole",
    "/chain.guard.v1.GuardSignerService/BatchSignProtectedActions",
    "/chain.guard.v1.GuardSignerService/CreateGuardSignerWallet",
    "/chain.guard.v1.GuardSignerService/ExportGuardSignerWallet",
    "/chain.guard.v1.GuardSignerService/RotateGuardSignerWallet",
    "/chain.guard.v1.GuardSignerService/SignProtectedAction",
    "/chain.withdraw.v1.AutoWithdrawService/DeleteAutoWithdrawRule",
    "/chain.withdraw.v1.AutoWithdrawService/SetAutoWithdrawRule",
    "/chain.withdraw.v1.AutoWithdrawService/SetAutoWithdrawRuleEnabled",
    "/chain.withdraw.v1.WithdrawService/CreateWalletTradingToFundingBatch",
    "/chain.withdraw.v1.WithdrawService/CreateWalletTradingWithdraw",
    "/integrators.v1.IntegratorApprovalService/ApproveIntegratorFee",
    "/integrators.v1.IntegratorApprovalService/GetIntegrator",
    "/integrators.v1.IntegratorApprovalService/RevokeIntegratorFee",
    "/integrators.v1.IntegratorRegistrationService/DeregisterIntegrator",
    "/integrators.v1.IntegratorRegistrationService/GetIntegratorProfile",
    "/integrators.v1.IntegratorRegistrationService/RegisterIntegrator",
    "/integrators.v1.IntegratorRegistrationService/UpdateIntegrator",
    "/notifications.v1.NotificationService/MarkAllNotificationsRead",
    "/notifications.v1.NotificationService/MarkNotificationsRead",
    "/notifications.v1.NotificationService/MarkNotificationsUnread",
    "/rewards.v1.RewardCampaignService/AcknowledgeMyRewardAward",
    "/rewards.v1.RewardCampaignService/SetMyRewardDestination",
    "/strategies.v1.StrategiesService/AddBotFunds",
    "/strategies.v1.StrategiesService/DeployBot",
    "/strategies.v1.StrategiesService/PublishStrategyVersion",
    "/strategies.v1.StrategiesService/ReportCommunityStrategy",
    "/strategies.v1.StrategiesService/UnpublishStrategy",
    "/swap.quickswap.v1.QuickSwapBrokerService/CreateKey",
    "/swap.quickswap.v1.QuickSwapBrokerService/InviteMember",
    "/swap.quickswap.v1.QuickSwapBrokerService/ListBrokerActivity",
    "/swap.quickswap.v1.QuickSwapBrokerService/ListMembers",
    "/swap.quickswap.v1.QuickSwapBrokerService/ListMyBrokers",
    "/swap.quickswap.v1.QuickSwapBrokerService/RemoveMember",
    "/swap.quickswap.v1.QuickSwapBrokerService/RequestVaultAllowlistChange",
    "/swap.quickswap.v1.QuickSwapBrokerService/RespondToInvite",
    "/swap.quickswap.v1.QuickSwapBrokerService/RevokeKey",
    "/swap.quickswap.v1.QuickSwapBrokerService/SetMemberRole",
    "/swap.quickswap.v1.QuickSwapBrokerService/TransferOwnership",
    "/swap.quickswap.v1.QuickSwapReferralService/CheckReferralCode",
    "/swap.quickswap.v1.QuickSwapReferralService/EnrollReferralPartner",
    "/swap.quickswap.v1.QuickSwapReferralService/GetReferralPartner",
    "/swap.quickswap.v1.QuickSwapReferralService/GetReferralStats",
    "/swap.quickswap.v1.QuickSwapReferralService/GetReferredQuickSwap",
    "/swap.quickswap.v1.QuickSwapReferralService/ListReferralLedger",
    "/swap.quickswap.v1.QuickSwapReferralService/ListReferredQuickSwaps",
    "/swap.quickswap.v1.QuickSwapReferralService/SetReferralCode",
    "/swap.quickswap.v1.QuickSwapReferralService/SubmitPartnershipApplication",
    "/transfer.v1.InternalTransferService/GetInternalTransfer",
];

/// Refuses `procedure` before sending when it is session-only: an
/// [`Error::SessionRequired`] with no answer, as nothing was sent.
pub(crate) fn refuse_session_only(procedure: &str) -> Result<()> {
    if SESSION_ONLY_PROCEDURES.binary_search(&procedure).is_err() {
        return Ok(());
    }
    Err(Error::SessionRequired {
        answer: None,
        message: format!(
            "{procedure}: interactive session required; the API accepts only a user's \
             session token for this method and refuses an API key, so it was not sent"
        ),
        problem: None,
    })
}
