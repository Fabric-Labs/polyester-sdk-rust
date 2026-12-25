//! Decode vip.v1 responses into public SDK models.

use crate::errors::{Error, Result};
use crate::models::{NextVIPTierThresholds, VIPMetricQuality, VIPStatus, VIPTier, VIPTiersList};
use crate::proto::vip::v1::{
    GetVIPStatusResponse, ListVIPTiersResponse,
    NextVIPTierThresholds as ProtoNextVIPTierThresholds, VIPMetricQuality as ProtoVIPMetricQuality,
    VIPMetricStatus, VIPTier as ProtoVIPTier,
};
use buffa::Enumeration;
use buffa_types::google::protobuf::Timestamp;

/// Whether `value` is the contract's AOP threshold: a positive decimal of at
/// most 40 characters, `^(0[.][0-9]{1,18}|[1-9][0-9]{0,20}([.][0-9]{1,18})?)$`.
fn is_aop_threshold(value: &str) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let (whole, fraction) = match value.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (value, None),
    };
    let fraction_ok = fraction.is_none_or(|f| digits(f) && f.len() <= 18);
    value.len() <= 40
        && fraction_ok
        && digits(whole)
        && if whole == "0" {
            fraction.is_some()
        } else {
            !whole.starts_with('0') && whole.len() <= 21
        }
}

/// Refuses a field the contract requires (min_len 1); blank is as absent.
fn require_text(operation: &str, field: &str, value: &str) -> Result<()> {
    if value.trim().is_empty() {
        return Err(Error::response_contract(
            operation,
            format!("missing {field}"),
        ));
    }
    Ok(())
}

fn clone_timestamp(ts: Option<&Timestamp>) -> Option<Timestamp> {
    ts.map(|t| Timestamp {
        seconds: t.seconds,
        nanos: t.nanos,
        ..Default::default()
    })
}

/// One VIP catalog row. VIP1 to VIP10 without an AOP threshold, a malformed
/// AOP threshold, or an empty volume threshold or fee rate is refused with
/// [`Error::ResponseContract`].
pub fn vip_tier_from_proto(msg: &ProtoVIPTier) -> Result<VIPTier> {
    match &msg.aop_threshold_usd {
        Some(aop) if !is_aop_threshold(aop) => {
            return Err(Error::response_contract(
                "ListVIPTiers",
                format!(
                    "VIP{} aop_threshold_usd {aop:?} is not a positive decimal",
                    msg.tier
                ),
            ));
        }
        None if msg.tier >= 1 => {
            return Err(Error::response_contract(
                "ListVIPTiers",
                format!("VIP{} has no aop_threshold_usd", msg.tier),
            ));
        }
        _ => {}
    }
    for (field, value) in [
        ("volume_threshold_usd", &msg.volume_threshold_usd),
        ("maker_fee_rate_percent", &msg.maker_fee_rate_percent),
        ("taker_fee_rate_percent", &msg.taker_fee_rate_percent),
    ] {
        require_text("ListVIPTiers", &format!("VIP{} {field}", msg.tier), value)?;
    }
    Ok(VIPTier {
        tier: msg.tier,
        volume_threshold_usd: msg.volume_threshold_usd.clone(),
        aop_threshold_usd: msg.aop_threshold_usd.clone(),
        maker_fee_rate_percent: msg.maker_fee_rate_percent.clone(),
        taker_fee_rate_percent: msg.taker_fee_rate_percent.clone(),
        subaccount_limit: msg.subaccount_limit,
    })
}

/// The tier catalog. A retention threshold outside 1 to 10000 basis points,
/// no `effective_from`, or a tier [`vip_tier_from_proto`] refuses is refused
/// with [`Error::ResponseContract`].
pub fn vip_tiers_list_from_proto(msg: &ListVIPTiersResponse) -> Result<VIPTiersList> {
    if !(1..=10_000).contains(&msg.retention_threshold_bp) {
        return Err(Error::response_contract(
            "ListVIPTiers",
            format!(
                "retention_threshold_bp {} is outside 1..10000",
                msg.retention_threshold_bp
            ),
        ));
    }
    if msg.effective_from.as_option().is_none() {
        return Err(Error::response_contract(
            "ListVIPTiers",
            "missing effective_from",
        ));
    }
    Ok(VIPTiersList {
        policy_version: msg.policy_version,
        effective_from: clone_timestamp(msg.effective_from.as_option()),
        retention_threshold_bp: msg.retention_threshold_bp,
        tiers: msg
            .tiers
            .iter()
            .map(vip_tier_from_proto)
            .collect::<Result<_>>()?,
    })
}

/// Next-tier entry thresholds. A tier of 0 or an empty threshold is refused
/// with [`Error::ResponseContract`].
pub fn next_vip_tier_thresholds_from_proto(
    msg: &ProtoNextVIPTierThresholds,
) -> Result<NextVIPTierThresholds> {
    if msg.tier < 1 {
        return Err(Error::response_contract(
            "GetVIPStatus",
            "next_tier_thresholds.tier is 0",
        ));
    }
    require_text(
        "GetVIPStatus",
        "next_tier_thresholds.volume_threshold_usd",
        &msg.volume_threshold_usd,
    )?;
    require_text(
        "GetVIPStatus",
        "next_tier_thresholds.aop_threshold_usd",
        &msg.aop_threshold_usd,
    )?;
    Ok(NextVIPTierThresholds {
        tier: msg.tier,
        volume_threshold_usd: msg.volume_threshold_usd.clone(),
        aop_threshold_usd: msg.aop_threshold_usd.clone(),
    })
}

/// The caller's VIP status. No `policy_effective_from`, an empty settled
/// volume or average AOP, or next-tier thresholds
/// [`next_vip_tier_thresholds_from_proto`] refuses is refused with
/// [`Error::ResponseContract`].
pub fn vip_status_from_proto(msg: &GetVIPStatusResponse) -> Result<VIPStatus> {
    if msg.policy_effective_from.as_option().is_none() {
        return Err(Error::response_contract(
            "GetVIPStatus",
            "missing policy_effective_from",
        ));
    }
    for (field, value) in [
        ("settled_volume_30d_usd", &msg.settled_volume_30d_usd),
        ("average_aop_30d_usd", &msg.average_aop_30d_usd),
    ] {
        if let Some(value) = value {
            require_text("GetVIPStatus", field, value)?;
        }
    }
    Ok(VIPStatus {
        tier: msg.tier,
        volume_tier: msg.volume_tier,
        aop_tier: msg.aop_tier,
        settled_volume_30d_usd: msg.settled_volume_30d_usd.clone(),
        average_aop_30d_usd: msg.average_aop_30d_usd.clone(),
        policy_version: msg.policy_version,
        policy_effective_from: clone_timestamp(msg.policy_effective_from.as_option()),
        effective_from: clone_timestamp(msg.effective_from.as_option()),
        evaluated_at: clone_timestamp(msg.evaluated_at.as_option()),
        metrics_as_of: clone_timestamp(msg.metrics_as_of.as_option()),
        next_tier_thresholds: msg
            .next_tier_thresholds
            .as_option()
            .map(next_vip_tier_thresholds_from_proto)
            .transpose()?,
        settled_volume_quality: msg
            .settled_volume_quality
            .as_option()
            .map(vip_metric_quality_from_proto),
        average_aop_quality: msg
            .average_aop_quality
            .as_option()
            .map(vip_metric_quality_from_proto),
    })
}

fn vip_metric_quality_from_proto(msg: &ProtoVIPMetricQuality) -> VIPMetricQuality {
    let status = match msg.status.as_known() {
        Some(VIPMetricStatus::METRIC_UNSPECIFIED) => String::new(),
        Some(status) => status
            .proto_name()
            .trim_start_matches("METRIC_")
            .to_ascii_lowercase(),
        None => format!("unknown({})", msg.status.to_i32()),
    };
    VIPMetricQuality {
        status,
        incomplete_hours: msg.incomplete_hours,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::vip::v1::VIPTier as ProtoVIPTier;

    fn ts(seconds: i64, nanos: i32) -> Timestamp {
        Timestamp {
            seconds,
            nanos,
            ..Default::default()
        }
    }

    #[test]
    fn vip_status_reports_metric_quality() {
        let msg = GetVIPStatusResponse {
            tier: 2,
            settled_volume_30d_usd: Some("1250000".into()),
            settled_volume_quality: ProtoVIPMetricQuality {
                status: VIPMetricStatus::PRICE_UNAVAILABLE.into(),
                incomplete_hours: 3,
                ..Default::default()
            }
            .into(),
            average_aop_quality: ProtoVIPMetricQuality {
                status: VIPMetricStatus::COMPLETE.into(),
                ..Default::default()
            }
            .into(),
            policy_effective_from: ts(10, 0).into(),
            ..Default::default()
        };
        let status = vip_status_from_proto(&msg).unwrap();
        assert_eq!(
            status.settled_volume_quality,
            Some(VIPMetricQuality {
                status: "price_unavailable".into(),
                incomplete_hours: 3,
            })
        );
        assert_eq!(
            status.average_aop_quality,
            Some(VIPMetricQuality {
                status: "complete".into(),
                incomplete_hours: 0,
            })
        );

        let unknown = GetVIPStatusResponse {
            settled_volume_quality: ProtoVIPMetricQuality {
                status: buffa::EnumValue::Unknown(9),
                ..Default::default()
            }
            .into(),
            policy_effective_from: ts(10, 0).into(),
            ..Default::default()
        };
        let status = vip_status_from_proto(&unknown).unwrap();
        assert_eq!(status.settled_volume_quality.unwrap().status, "unknown(9)");
        assert_eq!(status.average_aop_quality, None);
    }

    /// A catalog that keeps the contract: VIP0 without an AOP threshold, VIP1
    /// to VIP10 with one.
    fn catalog() -> ListVIPTiersResponse {
        ListVIPTiersResponse {
            policy_version: 1,
            effective_from: ts(1_700_000_000, 0).into(),
            retention_threshold_bp: 8000,
            tiers: (0..=10)
                .map(|tier| ProtoVIPTier {
                    tier,
                    volume_threshold_usd: (tier * 100_000).to_string(),
                    aop_threshold_usd: (tier > 0).then(|| format!("{}.5", tier * 10_000)),
                    maker_fee_rate_percent: "0.02".into(),
                    taker_fee_rate_percent: "0.05".into(),
                    subaccount_limit: tier * 100,
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        }
    }

    fn status() -> GetVIPStatusResponse {
        GetVIPStatusResponse {
            tier: 1,
            volume_tier: 1,
            aop_tier: 1,
            settled_volume_30d_usd: Some("100".into()),
            average_aop_30d_usd: Some("50".into()),
            policy_version: 1,
            policy_effective_from: ts(10, 0).into(),
            next_tier_thresholds: ProtoNextVIPTierThresholds {
                tier: 2,
                volume_threshold_usd: "500000".into(),
                aop_threshold_usd: "150000".into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        }
    }

    /// The contract's rules on the tier catalog and status that the
    /// TypeScript SDK enforces too, and the AOP threshold's own pattern: each
    /// breach is refused as a response contract violation, never returned.
    #[test]
    fn vip_catalog_and_status_refuse_what_the_contract_forbids() {
        let tiers = vip_tiers_list_from_proto(&catalog()).unwrap().tiers;
        assert_eq!(
            (tiers[0].subaccount_limit, tiers[10].subaccount_limit),
            (0, 1000)
        );
        assert!(vip_status_from_proto(&status()).is_ok());
        type Edit = fn(&mut ListVIPTiersResponse);
        let breaches: [(&str, Edit); 12] = [
            ("retention 0", |m| m.retention_threshold_bp = 0),
            ("retention above 10000", |m| {
                m.retention_threshold_bp = 10_001
            }),
            ("empty AOP", |m| {
                m.tiers[1].aop_threshold_usd = Some(String::new())
            }),
            ("AOP over 40 characters", |m| {
                m.tiers[1].aop_threshold_usd =
                    Some(format!("{}.{}", "1".repeat(21), "1".repeat(19)))
            }),
            ("AOP of 0", |m| {
                m.tiers[1].aop_threshold_usd = Some("0".into())
            }),
            ("AOP with a sign", |m| {
                m.tiers[1].aop_threshold_usd = Some("-5".into())
            }),
            ("VIP1 without AOP", |m| m.tiers[1].aop_threshold_usd = None),
            ("VIP10 without AOP", |m| {
                m.tiers[10].aop_threshold_usd = None
            }),
            ("blank volume", |m| {
                m.tiers[2].volume_threshold_usd = " ".into()
            }),
            ("blank maker rate", |m| {
                m.tiers[2].maker_fee_rate_percent.clear()
            }),
            ("blank taker rate", |m| {
                m.tiers[2].taker_fee_rate_percent.clear()
            }),
            ("no effective_from", |m| {
                m.effective_from = Default::default()
            }),
        ];
        for (name, edit) in breaches {
            let mut msg = catalog();
            edit(&mut msg);
            let err = vip_tiers_list_from_proto(&msg).unwrap_err();
            assert!(
                matches!(&err, crate::Error::ResponseContract { .. })
                    && err.to_string().contains("ListVIPTiers"),
                "{name}: {err:?}"
            );
        }
        type StatusEdit = fn(&mut GetVIPStatusResponse);
        let breaches: [(&str, StatusEdit); 6] = [
            ("no policy_effective_from", |m| {
                m.policy_effective_from = Default::default()
            }),
            ("blank settled volume", |m| {
                m.settled_volume_30d_usd = Some(" ".into())
            }),
            ("blank average AOP", |m| {
                m.average_aop_30d_usd = Some(String::new())
            }),
            ("next tier 0", |m| {
                m.next_tier_thresholds.get_or_insert_default().tier = 0
            }),
            ("next tier blank volume", |m| {
                m.next_tier_thresholds
                    .get_or_insert_default()
                    .volume_threshold_usd
                    .clear()
            }),
            ("next tier blank AOP", |m| {
                m.next_tier_thresholds
                    .get_or_insert_default()
                    .aop_threshold_usd = " ".into()
            }),
        ];
        for (name, edit) in breaches {
            let mut msg = status();
            edit(&mut msg);
            let err = vip_status_from_proto(&msg).unwrap_err();
            assert!(
                matches!(&err, crate::Error::ResponseContract { .. })
                    && err.to_string().contains("GetVIPStatus"),
                "{name}: {err:?}"
            );
        }
    }

    #[test]
    fn vip_tiers_preserve_optional_aop_and_timestamps() {
        let msg = ListVIPTiersResponse {
            policy_version: 7,
            effective_from: ts(1_700_000_000, 250_000_000).into(),
            retention_threshold_bp: 9500,
            tiers: vec![
                ProtoVIPTier {
                    tier: 0,
                    volume_threshold_usd: "0".into(),
                    maker_fee_rate_percent: "0.02".into(),
                    taker_fee_rate_percent: "0.05".into(),
                    ..Default::default()
                },
                ProtoVIPTier {
                    tier: 1,
                    volume_threshold_usd: "100000".into(),
                    aop_threshold_usd: Some("50000.5".into()),
                    maker_fee_rate_percent: "0.01".into(),
                    taker_fee_rate_percent: "0.04".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let result = vip_tiers_list_from_proto(&msg).unwrap();
        assert_eq!(result.policy_version, 7);
        assert_eq!(result.retention_threshold_bp, 9500);
        assert_eq!(
            result.effective_from.as_ref().map(|t| (t.seconds, t.nanos)),
            Some((1_700_000_000, 250_000_000))
        );
        assert!(result.tiers[0].aop_threshold_usd.is_none());
        assert_eq!(
            result.tiers[1].aop_threshold_usd.as_deref(),
            Some("50000.5")
        );
        assert_eq!(result.tiers[1].volume_threshold_usd, "100000");
    }

    #[test]
    fn vip_status_omits_unset_qualification_fields() {
        let msg = GetVIPStatusResponse {
            policy_version: 1,
            policy_effective_from: ts(1_700_000_100, 0).into(),
            ..Default::default()
        };
        let status = vip_status_from_proto(&msg).unwrap();
        assert_eq!(status.tier, 0);
        assert!(status.settled_volume_30d_usd.is_none());
        assert!(status.average_aop_30d_usd.is_none());
        assert!(status.effective_from.is_none());
        assert!(status.evaluated_at.is_none());
        assert!(status.metrics_as_of.is_none());
        assert!(status.next_tier_thresholds.is_none());
        assert_eq!(
            status
                .policy_effective_from
                .as_ref()
                .map(|t| (t.seconds, t.nanos)),
            Some((1_700_000_100, 0))
        );
    }

    #[test]
    fn vip_status_surfaces_next_tier_and_metrics() {
        let msg = GetVIPStatusResponse {
            tier: 2,
            volume_tier: 2,
            aop_tier: 1,
            settled_volume_30d_usd: Some("250000.12".into()),
            average_aop_30d_usd: Some("80000".into()),
            policy_version: 3,
            policy_effective_from: ts(10, 0).into(),
            effective_from: ts(20, 0).into(),
            evaluated_at: ts(30, 0).into(),
            metrics_as_of: ts(40, 0).into(),
            next_tier_thresholds: ProtoNextVIPTierThresholds {
                tier: 3,
                volume_threshold_usd: "500000".into(),
                aop_threshold_usd: "150000".into(),
                ..Default::default()
            }
            .into(),
            ..Default::default()
        };
        let status = vip_status_from_proto(&msg).unwrap();
        assert_eq!(status.settled_volume_30d_usd.as_deref(), Some("250000.12"));
        let next = status.next_tier_thresholds.expect("next tier");
        assert_eq!(next.tier, 3);
        assert_eq!(status.metrics_as_of.as_ref().map(|t| t.seconds), Some(40));
    }
}
