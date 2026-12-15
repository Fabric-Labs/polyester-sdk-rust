//! Sub-account and API-key policies (`auth.v1.PolicyService`): their list
//! and get reads, and realtime streams of their updates.

use super::{ServiceContext, scope, unary};
use crate::codecs::decode::{
    api_policies_list_from_proto, get_api_policy_from_proto, get_subaccount_policy_from_proto,
    require_echoed_id, subaccount_policies_list_from_proto,
};
use crate::connect::auth::v1::PolicyServiceClient;
use crate::errors::Result;
use crate::models::{
    ApiPoliciesList, ApiPolicy, SpotMarketRule, SubAccountScope, SubaccountPoliciesList,
    SubaccountPolicy,
};
use crate::proto::auth::v1::{
    GetApiPolicyRequest, GetSubaccountPolicyRequest, ListApiPoliciesRequest,
    ListSubaccountPoliciesRequest,
};
use crate::public_id::{self as pid, fields::auth_v1 as f};
use crate::transport::SharedTransport;

/// The account's sub-account and API-key policies: their list and get reads,
/// with an API key or a session (sub-account policies need
/// `READ_SUBACCOUNT_POLICIES` on an API key's policy, API-key policies
/// `READ_API_POLICIES`), and realtime streams of their updates. Policy writes
/// take an interactive session and are not wrapped.
#[derive(Clone)]
pub struct PoliciesService {
    pub(crate) ctx: ServiceContext,
}

impl PoliciesService {
    pub fn new(ctx: ServiceContext) -> Self {
        Self { ctx }
    }

    fn client(&self) -> PolicyServiceClient<SharedTransport> {
        PolicyServiceClient::new(
            self.ctx.factory.transport(),
            self.ctx.factory.connect_config(),
        )
    }

    /// Names each spot market rule's market from the client's catalog.
    fn name_markets(&self, rules: &mut [SpotMarketRule]) {
        for rule in rules {
            rule.symbol = self.ctx.catalogs.display_symbol(rule.symbol_id);
        }
    }

    /// The sub-account policies the caller may read, to load them at start-up
    /// or again after a gap in [`Self::subscribe_subaccount_policies`].
    /// `subaccount_id` selects the sub-account as the other account reads
    /// do: without one ([`SubAccountScope::Main`], or no default sub-account)
    /// it lists the policies the main account owns; with one, a current
    /// member reads the policy attached to that sub-account, and the owner
    /// still sees every policy their main account owns. A key scoped to a
    /// sub-account sees only the policy attached to it. The list is not paged.
    pub async fn list_subaccount_policies(
        &self,
        subaccount_id: SubAccountScope,
    ) -> Result<SubaccountPoliciesList> {
        let req = ListSubaccountPoliciesRequest {
            subaccount_id: scope::resolve_subaccount(&self.ctx, subaccount_id)?,
            ..Default::default()
        };
        let client = self.client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/auth.v1.PolicyService/ListSubaccountPolicies",
            req,
            |req, opts| client.list_subaccount_policies_with_options(req, opts),
        )
        .await?
        .into_owned();
        let mut list = subaccount_policies_list_from_proto(&resp)?;
        for policy in &mut list.policies {
            self.name_markets(&mut policy.spot_markets);
        }
        Ok(list)
    }

    /// One sub-account policy by its public ID, with the sub-account selected
    /// as for [`Self::list_subaccount_policies`]: without one the policy must
    /// be owned by the main account. A `policy_id` that is no public ID, or
    /// names 0, is refused with [`crate::Error::Validation`] before sending; a
    /// reply naming another policy, or none, is an
    /// [`crate::Error::ResponseContract`].
    pub async fn get_subaccount_policy(
        &self,
        policy_id: &str,
        subaccount_id: SubAccountScope,
    ) -> Result<SubaccountPolicy> {
        let req = GetSubaccountPolicyRequest {
            policy_id: pid::parse_input(
                f::get_subaccount_policy_request::POLICY_ID,
                policy_id,
                "policy_id",
            )?,
            subaccount_id: scope::resolve_subaccount(&self.ctx, subaccount_id)?,
            ..Default::default()
        };
        let client = self.client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/auth.v1.PolicyService/GetSubaccountPolicy",
            req,
            |req, opts| client.get_subaccount_policy_with_options(req, opts),
        )
        .await?
        .into_owned();
        let mut policy = get_subaccount_policy_from_proto(&resp)?;
        require_echoed_id(
            "GetSubaccountPolicy",
            "policy_id",
            &policy.policy_id,
            policy_id,
        )?;
        self.name_markets(&mut policy.spot_markets);
        Ok(policy)
    }

    /// The API-key policies the caller may read, to load them at start-up or
    /// again after a gap in [`Self::subscribe_api_policies`]. It takes no
    /// sub-account: without `key_id` it lists the policies the main account
    /// owns; `key_id` names an API key (`ak_...`) for delegated
    /// administration and is sent as given, for the server to check. A key
    /// scoped to a sub-account sees only the policies of that sub-account's
    /// keys. The list is not paged.
    pub async fn list_api_policies(&self, key_id: Option<&str>) -> Result<ApiPoliciesList> {
        let req = ListApiPoliciesRequest {
            key_id: key_id.map(str::to_owned),
            ..Default::default()
        };
        let client = self.client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/auth.v1.PolicyService/ListApiPolicies",
            req,
            |req, opts| client.list_api_policies_with_options(req, opts),
        )
        .await?
        .into_owned();
        let mut list = api_policies_list_from_proto(&resp)?;
        for policy in &mut list.policies {
            self.name_markets(&mut policy.spot_markets);
        }
        Ok(list)
    }

    /// One API-key policy by its public ID, with `key_id` as for
    /// [`Self::list_api_policies`]: without it the policy must be owned by the
    /// main account. A `policy_id` that is no public ID, or names 0, is
    /// refused with [`crate::Error::Validation`] before sending; a reply
    /// naming another policy, or none, is an
    /// [`crate::Error::ResponseContract`].
    pub async fn get_api_policy(&self, policy_id: &str, key_id: Option<&str>) -> Result<ApiPolicy> {
        let req = GetApiPolicyRequest {
            policy_id: pid::parse_input(
                f::get_api_policy_request::POLICY_ID,
                policy_id,
                "policy_id",
            )?,
            key_id: key_id.map(str::to_owned),
            ..Default::default()
        };
        let client = self.client();
        let resp = unary::await_auth(
            &self.ctx.factory,
            "/auth.v1.PolicyService/GetApiPolicy",
            req,
            |req, opts| client.get_api_policy_with_options(req, opts),
        )
        .await?
        .into_owned();
        let mut policy = get_api_policy_from_proto(&resp)?;
        require_echoed_id("GetApiPolicy", "policy_id", &policy.policy_id, policy_id)?;
        self.name_markets(&mut policy.spot_markets);
        Ok(policy)
    }
}

impl PoliciesService {
    /// Subscribe to private subaccount policy updates; the same stream as
    /// [`Self::subscribe_subaccount_policies`].
    pub async fn subscribe(
        &self,
        account_id: Option<&str>,
    ) -> Result<crate::realtime::TypedSubscription<crate::models::SubaccountPolicy>> {
        self.subscribe_subaccount_policies(account_id).await
    }

    /// Subscribe to the account's own sub-account policies
    /// (`private:auth:subaccount-policies:acc_{account}:proto`). An API key needs
    /// `READ_SUBACCOUNT_POLICIES`; a token refusal carries that read's error
    /// code. Policies of sub-accounts the account reaches through a delegated
    /// role are on a separate stream for signed-in sessions only, which this
    /// API-key SDK does not subscribe to.
    pub async fn subscribe_subaccount_policies(
        &self,
        account_id: Option<&str>,
    ) -> Result<crate::realtime::TypedSubscription<crate::models::SubaccountPolicy>> {
        let account = scope::resolve_account_channel_id(&self.ctx, account_id)?;
        let channel = format!("private:auth:subaccount-policies:{account}:proto");
        self.ctx
            .realtime
            .subscribe_proto(
                &channel,
                crate::codecs::decode::subaccount_policy_from_bytes,
            )
            .await
    }

    /// Subscribe to the account's own API-key policies
    /// (`private:auth:api-policies:acc_{account}:proto`). An API key needs
    /// `READ_API_POLICIES`; a token refusal carries that read's error code.
    /// Policies of keys on sub-accounts administered through a delegated role
    /// are on a separate stream for signed-in sessions only.
    pub async fn subscribe_api_policies(
        &self,
        account_id: Option<&str>,
    ) -> Result<crate::realtime::TypedSubscription<crate::models::ApiPolicy>> {
        let account = scope::resolve_account_channel_id(&self.ctx, account_id)?;
        let channel = format!("private:auth:api-policies:{account}:proto");
        self.ctx
            .realtime
            .subscribe_proto(&channel, crate::codecs::decode::api_policy_from_bytes)
            .await
    }
}
