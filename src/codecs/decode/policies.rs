//! Policy decoders.

use crate::codecs::decode::common::require_id;
use crate::errors::{Error, Result};
use crate::models::{
    ApiPoliciesList, ApiPolicy, PolicyTemplateSource, SpotMarketRule, SubaccountPoliciesList,
    SubaccountPolicy,
};
use crate::proto::auth::v1::{
    ApiPolicyView, CreateApiPolicyResponse, CreateSubaccountPolicyResponse, GetApiPolicyResponse,
    GetSubaccountPolicyResponse, ListApiPoliciesResponse, ListSubaccountPoliciesResponse,
    PolicyAction, SpotMarketRule as ProtoSpotMarketRule, SubaccountPolicyView,
    UpdateApiPolicyResponse, UpdateSubaccountPolicyResponse, market_scope,
};
use crate::public_id::{self as pid, IdKind, fields::auth_v1 as f};

/// Contract label for a market scope: `"ALL"` or `"ALLOWLIST"`, empty when
/// unspecified, and `UNKNOWN(n)` for a value newer than this SDK.
fn market_scope_label(scope: &buffa::EnumValue<market_scope::Value>) -> String {
    match scope.as_known() {
        Some(market_scope::Value::ALL) => "ALL".to_owned(),
        Some(market_scope::Value::ALLOWLIST) => "ALLOWLIST".to_owned(),
        Some(market_scope::Value::UNSPECIFIED) => String::new(),
        None => format!("UNKNOWN({})", scope.to_i32()),
    }
}

/// Granted policy actions by proto name, skipping unset entries;
/// `UNKNOWN(n)` for an action newer than this SDK.
fn policy_actions(actions: &[buffa::EnumValue<PolicyAction>]) -> Vec<String> {
    actions
        .iter()
        .filter(|action| action.to_i32() != 0)
        .map(crate::codecs::decode::enum_proto_name)
        .collect()
}

fn spot_market_rule_from_proto(msg: &ProtoSpotMarketRule) -> SpotMarketRule {
    SpotMarketRule {
        symbol_id: msg.symbol_id,
        symbol: String::new(),
    }
}

/// A copy's template lineage: `None` when the policy is no copy (both 0),
/// refused with `Error::ResponseContract` when only one half is set.
fn template_source(
    operation: &str,
    kind: IdKind,
    template_id: u64,
    template_revision: u64,
) -> Result<Option<PolicyTemplateSource>> {
    match (template_id, template_revision) {
        (0, 0) => Ok(None),
        (0, _) | (_, 0) => Err(Error::response_contract(
            operation,
            format!(
                "incomplete template lineage: source_template_id {template_id}, \
                 source_template_revision {template_revision}"
            ),
        )),
        (id, revision) => Ok(Some(PolicyTemplateSource {
            template_id: pid::text(kind, id),
            template_revision: revision,
        })),
    }
}

/// Decode a sub-account policy, refused with `Error::ResponseContract` when
/// its template lineage names a template without its revision or the reverse.
pub fn subaccount_policy_from_proto(msg: &SubaccountPolicyView) -> Result<SubaccountPolicy> {
    Ok(SubaccountPolicy {
        policy_id: pid::text(f::subaccount_policy_view::ID, msg.id),
        name: msg.name.clone(),
        description: msg.description.clone(),
        spot_markets: msg
            .spot_markets
            .iter()
            .map(spot_market_rule_from_proto)
            .collect(),
        spot_market_scope: market_scope_label(&msg.spot_market_scope),
        max_order_notional: msg.max_order_notional,
        max_open_orders: msg.max_open_orders,
        trading_halted: msg.trading_halted,
        revision: msg.revision,
        actions: policy_actions(&msg.actions),
        is_template: msg.is_template,
        source_template: template_source(
            "SubaccountPolicy",
            f::subaccount_policy_view::SOURCE_TEMPLATE_ID,
            msg.source_template_id,
            msg.source_template_revision,
        )?,
        created_at: msg.created_at.as_option().cloned(),
        updated_at: msg.updated_at.as_option().cloned(),
    })
}

/// A sub-account policy read or written, refused with `Error::ResponseContract`
/// when the reply has none or it has no ID.
pub(crate) fn required_subaccount_policy(
    operation: &str,
    policy: Option<&SubaccountPolicyView>,
) -> Result<SubaccountPolicy> {
    let policy = policy.ok_or_else(|| Error::response_contract(operation, "missing policy"))?;
    require_id(operation, "policy id", policy.id)?;
    subaccount_policy_from_proto(policy)
}

pub fn subaccount_policies_list_from_proto(
    msg: &ListSubaccountPoliciesResponse,
) -> Result<SubaccountPoliciesList> {
    Ok(SubaccountPoliciesList {
        policies: msg
            .policies
            .iter()
            .map(|policy| required_subaccount_policy("ListSubaccountPolicies", Some(policy)))
            .collect::<Result<_>>()?,
    })
}

pub fn get_subaccount_policy_from_proto(
    msg: &GetSubaccountPolicyResponse,
) -> Result<SubaccountPolicy> {
    required_subaccount_policy("GetSubaccountPolicy", msg.policy.as_option())
}

pub fn create_subaccount_policy_from_proto(
    msg: &CreateSubaccountPolicyResponse,
) -> Result<SubaccountPolicy> {
    required_subaccount_policy("CreateSubaccountPolicy", msg.policy.as_option())
}

pub fn update_subaccount_policy_from_proto(
    msg: &UpdateSubaccountPolicyResponse,
) -> Result<SubaccountPolicy> {
    required_subaccount_policy("UpdateSubaccountPolicy", msg.policy.as_option())
}

/// Decode an API key policy, refused with `Error::ResponseContract` when its
/// template lineage names a template without its revision or the reverse.
pub fn api_policy_from_proto(msg: &ApiPolicyView) -> Result<ApiPolicy> {
    Ok(ApiPolicy {
        policy_id: pid::text(f::api_policy_view::ID, msg.id),
        name: msg.name.clone(),
        description: msg.description.clone(),
        spot_markets: msg
            .spot_markets
            .iter()
            .map(spot_market_rule_from_proto)
            .collect(),
        spot_market_scope: market_scope_label(&msg.spot_market_scope),
        revision: msg.revision,
        actions: policy_actions(&msg.actions),
        is_template: msg.is_template,
        source_template: template_source(
            "ApiPolicy",
            f::api_policy_view::SOURCE_TEMPLATE_ID,
            msg.source_template_id,
            msg.source_template_revision,
        )?,
        created_at: msg.created_at.as_option().cloned(),
        updated_at: msg.updated_at.as_option().cloned(),
    })
}

/// An API policy read or written, refused with `Error::ResponseContract` when
/// the reply has none or it has no ID.
pub(crate) fn required_api_policy(
    operation: &str,
    policy: Option<&ApiPolicyView>,
) -> Result<ApiPolicy> {
    let policy = policy.ok_or_else(|| Error::response_contract(operation, "missing policy"))?;
    require_id(operation, "policy id", policy.id)?;
    api_policy_from_proto(policy)
}

pub fn api_policies_list_from_proto(msg: &ListApiPoliciesResponse) -> Result<ApiPoliciesList> {
    Ok(ApiPoliciesList {
        policies: msg
            .policies
            .iter()
            .map(|policy| required_api_policy("ListApiPolicies", Some(policy)))
            .collect::<Result<_>>()?,
    })
}

pub fn get_api_policy_from_proto(msg: &GetApiPolicyResponse) -> Result<ApiPolicy> {
    required_api_policy("GetApiPolicy", msg.policy.as_option())
}

pub fn create_api_policy_from_proto(msg: &CreateApiPolicyResponse) -> Result<ApiPolicy> {
    required_api_policy("CreateApiPolicy", msg.policy.as_option())
}

pub fn update_api_policy_from_proto(msg: &UpdateApiPolicyResponse) -> Result<ApiPolicy> {
    required_api_policy("UpdateApiPolicy", msg.policy.as_option())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::public_id::{IdKind, test_id as pid};

    #[test]
    fn subaccount_policies_list_maps_ids() {
        let msg = ListSubaccountPoliciesResponse {
            policies: vec![SubaccountPolicyView {
                id: 42,
                name: "default".into(),
                description: "desc".into(),
                revision: 3,
                ..Default::default()
            }],
            ..Default::default()
        };
        let result = subaccount_policies_list_from_proto(&msg).unwrap();
        assert_eq!(result.policies.len(), 1);
        assert_eq!(result.policies[0].policy_id, pid(IdKind::Policy, 42));
        assert_eq!(result.policies[0].name, "default");
        assert_eq!(result.policies[0].revision, 3);
        assert!(result.policies[0].spot_markets.is_empty());
    }

    #[test]
    fn api_policies_list_maps_ids() {
        let msg = ListApiPoliciesResponse {
            policies: vec![ApiPolicyView {
                id: 7,
                name: "read-only".into(),
                revision: 2,
                spot_markets: vec![crate::proto::auth::v1::SpotMarketRule {
                    symbol_id: 3,
                    ..Default::default()
                }],
                ..Default::default()
            }],
            ..Default::default()
        };
        let result = api_policies_list_from_proto(&msg).unwrap();
        assert_eq!(result.policies.len(), 1);
        assert_eq!(result.policies[0].policy_id, pid(IdKind::Policy, 7));
        assert_eq!(result.policies[0].revision, 2);
        assert_eq!(result.policies[0].spot_markets.len(), 1);
        assert_eq!(result.policies[0].spot_markets[0].symbol_id, 3);
        assert_eq!(result.policies[0].spot_markets[0].symbol, "");
    }

    /// The account permissions that open deposit-address, sub-account and
    /// Guard Signer calls to API keys read by name and keep their numbers;
    /// `CREATE_DEPOSIT_ADDRESS` sits among the product actions' numbers, so
    /// account permissions are told apart by name, not by number range.
    #[test]
    fn account_permissions_for_deposit_subaccount_and_guard_signer_reads() {
        use crate::proto::auth::v1::PolicyAction;
        use buffa::Enumeration;

        let added = [
            (
                PolicyAction::CREATE_DEPOSIT_ADDRESS,
                "CREATE_DEPOSIT_ADDRESS",
                10,
            ),
            (
                PolicyAction::READ_DEPOSIT_ADDRESSES,
                "READ_DEPOSIT_ADDRESSES",
                0,
            ),
            (PolicyAction::READ_SUBACCOUNTS, "READ_SUBACCOUNTS", 0),
            (
                PolicyAction::READ_SUBACCOUNT_ACTIVITY,
                "READ_SUBACCOUNT_ACTIVITY",
                0,
            ),
            (
                PolicyAction::READ_SUBACCOUNT_MEMBERS,
                "READ_SUBACCOUNT_MEMBERS",
                0,
            ),
            (
                PolicyAction::READ_SUBACCOUNT_INVITES,
                "READ_SUBACCOUNT_INVITES",
                0,
            ),
            (
                PolicyAction::READ_GUARD_SIGNER_STATUS,
                "READ_GUARD_SIGNER_STATUS",
                0,
            ),
        ];
        let api = api_policy_from_proto(&ApiPolicyView {
            actions: added
                .iter()
                .map(|(action, _, _)| (*action).into())
                .collect(),
            ..Default::default()
        })
        .unwrap();
        let names: Vec<&str> = added.iter().map(|(_, name, _)| *name).collect();
        assert_eq!(api.actions, names);
        for (action, name, number) in added {
            assert_eq!(PolicyAction::from_proto_name(name), Some(action));
            if number != 0 {
                assert_eq!(action.to_i32(), number, "{name}");
            }
        }
    }

    /// The strategy fork, bot funds return and bot resume permissions, the
    /// API-key actions of `ForkStrategy`, `ReturnBotFunds` and `ResumeBot`,
    /// read by name on both policy kinds.
    #[test]
    fn fork_strategies_policy_action_reads_by_name() {
        use crate::proto::auth::v1::PolicyAction;

        let actions = vec![
            PolicyAction::READ_STRATEGIES.into(),
            PolicyAction::FORK_STRATEGIES.into(),
            PolicyAction::RETURN_STRATEGY_BOT_FUNDS.into(),
            PolicyAction::RESUME_STRATEGY_BOTS.into(),
        ];
        let api = api_policy_from_proto(&ApiPolicyView {
            actions: actions.clone(),
            ..Default::default()
        })
        .unwrap();
        let sub = subaccount_policy_from_proto(&SubaccountPolicyView {
            actions,
            ..Default::default()
        })
        .unwrap();
        for decoded in [&api.actions, &sub.actions] {
            assert_eq!(
                decoded,
                &[
                    "READ_STRATEGIES",
                    "FORK_STRATEGIES",
                    "RETURN_STRATEGY_BOT_FUNDS",
                    "RESUME_STRATEGY_BOTS"
                ]
            );
        }
    }

    /// The price-alert permissions read by name on both policy kinds and
    /// keep their numbers.
    #[test]
    fn price_alert_policy_actions_read_by_name() {
        use crate::proto::auth::v1::PolicyAction;
        use buffa::Enumeration;

        let actions = vec![
            PolicyAction::READ_PRICE_ALERTS.into(),
            PolicyAction::MANAGE_PRICE_ALERTS.into(),
        ];
        let api = api_policy_from_proto(&ApiPolicyView {
            actions: actions.clone(),
            ..Default::default()
        })
        .unwrap();
        let sub = subaccount_policy_from_proto(&SubaccountPolicyView {
            actions,
            ..Default::default()
        })
        .unwrap();
        for decoded in [&api.actions, &sub.actions] {
            assert_eq!(decoded, &["READ_PRICE_ALERTS", "MANAGE_PRICE_ALERTS"]);
        }
        assert_eq!(PolicyAction::READ_PRICE_ALERTS.to_i32(), 36);
        assert_eq!(PolicyAction::MANAGE_PRICE_ALERTS.to_i32(), 37);
    }

    /// The notification and account activity permissions read by name and
    /// keep their numbers.
    #[test]
    fn notification_and_activity_policy_actions_read_by_name() {
        use crate::proto::auth::v1::PolicyAction;
        use buffa::Enumeration;

        let api = api_policy_from_proto(&ApiPolicyView {
            actions: vec![
                PolicyAction::READ_NOTIFICATIONS.into(),
                PolicyAction::READ_ACCOUNT_ACTIVITY.into(),
            ],
            ..Default::default()
        })
        .unwrap();
        assert_eq!(api.actions, ["READ_NOTIFICATIONS", "READ_ACCOUNT_ACTIVITY"]);
        assert_eq!(PolicyAction::READ_NOTIFICATIONS.to_i32(), 41);
        assert_eq!(PolicyAction::READ_ACCOUNT_ACTIVITY.to_i32(), 42);
    }

    /// The statement export permission reads by name on both policy kinds
    /// and keeps its number.
    #[test]
    fn statement_export_policy_action_reads_by_name() {
        use crate::proto::auth::v1::PolicyAction;
        use buffa::Enumeration;

        let actions = vec![
            PolicyAction::READ_BALANCES.into(),
            PolicyAction::READ_STATEMENTS.into(),
        ];
        let api = api_policy_from_proto(&ApiPolicyView {
            actions: actions.clone(),
            ..Default::default()
        })
        .unwrap();
        let sub = subaccount_policy_from_proto(&SubaccountPolicyView {
            actions,
            ..Default::default()
        })
        .unwrap();
        for decoded in [&api.actions, &sub.actions] {
            assert_eq!(decoded, &["READ_BALANCES", "READ_STATEMENTS"]);
        }
        assert_eq!(PolicyAction::READ_STATEMENTS.to_i32(), 38);
        assert_eq!(
            PolicyAction::from_proto_name("READ_STATEMENTS"),
            Some(PolicyAction::READ_STATEMENTS)
        );
    }

    /// The dust conversion and funding flow permissions read by name on both
    /// policy kinds and keep their numbers.
    #[test]
    fn dust_and_funding_flow_policy_actions_read_by_name() {
        use crate::proto::auth::v1::PolicyAction;
        use buffa::Enumeration;

        let actions = vec![
            PolicyAction::CONVERT_DUST.into(),
            PolicyAction::READ_FUNDING_FLOWS.into(),
        ];
        let api = api_policy_from_proto(&ApiPolicyView {
            actions: actions.clone(),
            ..Default::default()
        })
        .unwrap();
        let sub = subaccount_policy_from_proto(&SubaccountPolicyView {
            actions,
            ..Default::default()
        })
        .unwrap();
        for decoded in [&api.actions, &sub.actions] {
            assert_eq!(decoded, &["CONVERT_DUST", "READ_FUNDING_FLOWS"]);
        }
        assert_eq!(PolicyAction::CONVERT_DUST.to_i32(), 39);
        assert_eq!(PolicyAction::READ_FUNDING_FLOWS.to_i32(), 40);
    }

    /// Every `PolicyAction`, the account permissions included,
    /// reads as its proto name and parses back to the same value. Unset
    /// entries are skipped and a value newer than this SDK keeps its number.
    #[test]
    fn policy_actions_round_trip_by_name() {
        use crate::proto::auth::v1::PolicyAction;
        use buffa::Enumeration;

        let known: Vec<PolicyAction> = PolicyAction::values()
            .iter()
            .copied()
            .filter(|action| *action != PolicyAction::UNSPECIFIED)
            .collect();
        for added in [
            PolicyAction::READ_API_KEYS,
            PolicyAction::READ_API_POLICIES,
            PolicyAction::READ_SUBACCOUNT_POLICIES,
            PolicyAction::READ_SUBACCOUNT_PERMISSIONS,
            PolicyAction::READ_VIP_STATUS,
            PolicyAction::READ_SOCIAL_VERIFICATION,
            PolicyAction::READ_PROFILE,
            PolicyAction::READ_ACCOUNT_DIRECTORY,
            PolicyAction::READ_WITHDRAW_VALIDATION,
            PolicyAction::READ_DAILY_CLAIMS,
            PolicyAction::CLAIM_DAILY_REWARD,
            PolicyAction::READ_CHECKPOINTS,
            PolicyAction::READ_REWARDS,
            PolicyAction::READ_STATEMENTS,
        ] {
            assert!(known.contains(&added), "{added:?}");
        }
        let mut actions: Vec<buffa::EnumValue<PolicyAction>> =
            known.iter().map(|action| (*action).into()).collect();
        actions.push(PolicyAction::UNSPECIFIED.into());
        actions.push(buffa::EnumValue::Unknown(99));

        let api = api_policy_from_proto(&ApiPolicyView {
            actions: actions.clone(),
            ..Default::default()
        })
        .unwrap();
        let sub = subaccount_policy_from_proto(&SubaccountPolicyView {
            actions,
            ..Default::default()
        })
        .unwrap();
        for decoded in [&api.actions, &sub.actions] {
            assert_eq!(decoded.len(), known.len() + 1, "{decoded:?}");
            for (name, action) in decoded.iter().zip(&known) {
                assert_eq!(name, action.proto_name());
                assert_eq!(PolicyAction::from_proto_name(name), Some(*action));
            }
            assert_eq!(decoded.last().map(String::as_str), Some("UNKNOWN(99)"));
        }
        assert!(
            api.actions
                .iter()
                .any(|name| name == "READ_WITHDRAW_VALIDATION")
        );
        assert!(api.actions.iter().any(|name| name == "CLAIM_DAILY_REWARD"));
    }

    /// Every policy read keeps when the policy was created and last updated,
    /// to the nanosecond, and reads `None` for a time the server leaves out:
    /// the list and get reads, the writes and both policy streams.
    #[test]
    fn policies_keep_their_created_and_updated_times() {
        use buffa::Message;
        use buffa_types::google::protobuf::Timestamp;

        let created = Timestamp {
            seconds: 1_794_505_093,
            nanos: 825_341_001,
            ..Default::default()
        };
        let updated = Timestamp {
            seconds: 1_794_591_493,
            nanos: 1,
            ..Default::default()
        };
        for (created_at, updated_at) in [
            (Some(created.clone()), Some(updated.clone())),
            (Some(created.clone()), None),
            (None, None),
        ] {
            let sub = SubaccountPolicyView {
                id: 42,
                created_at: created_at.clone().into(),
                updated_at: updated_at.clone().into(),
                ..Default::default()
            };
            let api = ApiPolicyView {
                id: 7,
                created_at: created_at.clone().into(),
                updated_at: updated_at.clone().into(),
                ..Default::default()
            };
            let want = (created_at.as_ref(), updated_at.as_ref());
            let subs = [
                subaccount_policies_list_from_proto(&ListSubaccountPoliciesResponse {
                    policies: vec![sub.clone()],
                    ..Default::default()
                })
                .unwrap()
                .policies
                .remove(0),
                get_subaccount_policy_from_proto(&GetSubaccountPolicyResponse {
                    policy: sub.clone().into(),
                    ..Default::default()
                })
                .unwrap(),
                update_subaccount_policy_from_proto(&UpdateSubaccountPolicyResponse {
                    policy: sub.clone().into(),
                    ..Default::default()
                })
                .unwrap(),
                super::super::subaccount_policy_from_bytes(&sub.encode_to_vec()).unwrap(),
            ];
            for policy in &subs {
                assert_eq!(
                    (policy.created_at.as_ref(), policy.updated_at.as_ref()),
                    want
                );
            }
            let apis = [
                api_policies_list_from_proto(&ListApiPoliciesResponse {
                    policies: vec![api.clone()],
                    ..Default::default()
                })
                .unwrap()
                .policies
                .remove(0),
                get_api_policy_from_proto(&GetApiPolicyResponse {
                    policy: api.clone().into(),
                    ..Default::default()
                })
                .unwrap(),
                create_api_policy_from_proto(&CreateApiPolicyResponse {
                    policy: api.clone().into(),
                    ..Default::default()
                })
                .unwrap(),
                super::super::api_policy_from_bytes(&api.encode_to_vec()).unwrap(),
            ];
            for policy in &apis {
                assert_eq!(
                    (policy.created_at.as_ref(), policy.updated_at.as_ref()),
                    want
                );
            }
        }
    }

    /// The policy models stay `Eq` now that they hold times.
    #[test]
    fn policy_models_stay_eq() {
        fn eq<T: Eq>() {}
        eq::<SubaccountPolicy>();
        eq::<SubaccountPoliciesList>();
        eq::<ApiPolicy>();
        eq::<ApiPoliciesList>();
    }
}
