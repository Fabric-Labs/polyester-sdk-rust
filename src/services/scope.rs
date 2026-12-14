use super::ServiceContext;
use super::held_rule::HeldRule;
use crate::codecs::scalars::{bare_account_id, parse_account_id, parse_account_id_or};
use crate::errors::{Error, Result};
use crate::models::SubAccountScope;

/// Refuse sub-account ID 0: on the wire 0 means unset (the main account), so
/// it must not be sent as an explicit sub-account.
pub fn explicit_subaccount(id: u64) -> Result<u64> {
    if id == 0 {
        return Err(Error::validation(
            "subaccount_id must be a non-zero ID, not 0",
        ));
    }
    Ok(id)
}

/// [`resolve_subaccount`] for an orders or triggers write, whose
/// sub-account the server authorizes after the request's schema and before
/// its handler's checks. One that decodes to 0, given or configured, names
/// none: its refusal, the same as [`resolve_subaccount`]'s, is held in
/// `held` at that place, and `None` is returned. Any other refusal, such as a
/// configured default that is no public ID, is returned at once.
pub(super) fn resolve_write_subaccount(
    ctx: &ServiceContext,
    sub_account: SubAccountScope,
    held: &mut HeldRule,
) -> Result<Option<u64>> {
    let default = match sub_account {
        SubAccountScope::Default => ctx.default_sub_account_id.as_deref(),
        _ => None,
    };
    let mut zero = None;
    let resolved = match (sub_account, default) {
        (SubAccountScope::Id(0), _) => Err(Error::validation(
            "subaccount_id must be a non-zero ID, not 0",
        ))
        .inspect_err(|err| zero = Some(err.clone())),
        (SubAccountScope::Default, Some(raw)) => {
            parse_account_id_or(raw, "subaccount_id", |message| {
                let err = Error::validation(message);
                zero = Some(err.clone());
                err
            })
            .map(Some)
        }
        _ => resolve_subaccount(ctx, sub_account),
    };
    match zero {
        Some(err) => {
            held.hold_account(err);
            Ok(None)
        }
        None => resolved,
    }
}

/// The sub-account a withdraw or internal transfer sends for `sub_account`,
/// 0 for the main account, or the refusal its API makes in its handler: one
/// that decodes to 0, given or configured, is refused as
/// [`resolve_subaccount`] refuses it, with no code; a configured default
/// that is no public ID is refused with `malformed_code`, naming no field.
pub(super) fn resolve_handler_subaccount(
    ctx: &ServiceContext,
    sub_account: SubAccountScope,
    malformed_code: &str,
) -> Result<u64> {
    match (sub_account, ctx.default_sub_account_id.as_deref()) {
        (SubAccountScope::Default, Some(raw)) => {
            let mut zero = false;
            parse_account_id_or(raw, "subaccount_id", |message| {
                zero = true;
                Error::validation(message)
            })
            .map_err(|err| match err {
                Error::Validation(message) if !zero => Error::code_refusal(malformed_code, message),
                err => err,
            })
        }
        _ => Ok(resolve_subaccount(ctx, sub_account)?.unwrap_or(0)),
    }
}

/// The sub-account ID a call sends for `sub_account`: `None` for the main
/// account. [`SubAccountScope::Default`] takes the configured default sub-account,
/// or the main account when none is configured; [`SubAccountScope::Main`] is
/// always the main account; [`SubAccountScope::Id`] is sent as given, and 0 is
/// refused.
pub fn resolve_subaccount(
    ctx: &ServiceContext,
    sub_account: SubAccountScope,
) -> Result<Option<u64>> {
    match sub_account {
        SubAccountScope::Main => Ok(None),
        SubAccountScope::Id(id) => explicit_subaccount(id).map(Some),
        SubAccountScope::Default => {
            // Only an unset default means none: a configured one, even empty
            // or blank, is parsed and refused when it is no base58 ID. One
            // that decodes to 0, such as "1", is refused like an explicit 0.
            let Some(s) = ctx.default_sub_account_id.as_deref() else {
                return Ok(None);
            };
            Ok(Some(parse_account_id(s, "subaccount_id")?))
        }
    }
}

/// The sub-account of a caller-built request whose sub-account field is an
/// `Option<u64>`: `None` takes the configured default sub-account, as
/// [`SubAccountScope::Default`] does, and an ID is sent unchanged (0 refused). A
/// request cannot name the main account explicitly while a default is
/// configured: use a typed helper with [`SubAccountScope::Main`] for that.
pub fn optional_subaccount(ctx: &ServiceContext, explicit: Option<u64>) -> Result<Option<u64>> {
    resolve_subaccount(
        ctx,
        explicit.map_or(SubAccountScope::Default, SubAccountScope::Id),
    )
}

/// The sub-account of a caller-built request whose sub-account field is a
/// plain `u64`, where 0 is unset: a non-zero ID is sent unchanged, and 0 takes
/// the configured default sub-account, as `None` does in
/// [`optional_subaccount`]. With no default it stays 0, the main account. A
/// request cannot name the main account explicitly while a default is
/// configured: use a typed helper with [`SubAccountScope::Main`] for that.
pub fn plain_subaccount(ctx: &ServiceContext, id: u64) -> Result<u64> {
    if id != 0 {
        return Ok(id);
    }
    Ok(optional_subaccount(ctx, None)?.unwrap_or(0))
}

pub fn require_account_id(ctx: &ServiceContext) -> Result<String> {
    ctx.default_account_id
        .clone()
        .ok_or_else(|| Error::validation("default_account_id is required for this call"))
}

/// Resolve the account ID from `explicit`, or else, only when it is `None`,
/// the configured default, as its bare base58 ID. Either may be bare or
/// carry the `acc_` prefix the API writes before it. One that decodes to 0,
/// such as `"1"`, or that is no base58 ID (empty, blank, a decimal-looking
/// `"0"`, another prefix, or with whitespace, which is not trimmed) is
/// refused: it would name the channel of account 0, or of no account.
pub fn resolve_account_id(ctx: &ServiceContext, explicit: Option<&str>) -> Result<String> {
    let account = match explicit {
        Some(value) => value.to_owned(),
        None => require_account_id(ctx)?,
    };
    parse_account_id(&account, "account_id")?;
    Ok(bare_account_id(&account).to_owned())
}

/// The account a private realtime channel names, resolved and checked as
/// [`resolve_account_id`] does, in the REST spelling the channel takes:
/// `acc_` and the base58 ID. The API refuses a channel with a bare ID.
pub fn resolve_account_channel_id(ctx: &ServiceContext, explicit: Option<&str>) -> Result<String> {
    let account = resolve_account_id(ctx, explicit)?;
    Ok(format!(
        "{}{account}",
        crate::codecs::scalars::ACCOUNT_REF_PREFIX
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codecs::scalars::format_id;

    const ACCOUNT: u64 = 2_305_843_009_213_693_953;
    const SUB: u64 = 8_215_573_541_720_371;

    fn client(default_account: Option<String>, default_sub: Option<String>) -> crate::Client {
        crate::Client::new(crate::Config {
            default_account_id: default_account,
            default_sub_account_id: default_sub,
            hydrate_catalogs: false,
            ..Default::default()
        })
        .expect("client")
    }

    /// The configured account and sub-account, and an account given
    /// explicitly, are taken bare or as the API writes them (`acc_` and the
    /// base58 ID); either reads as the bare ID, and a channel names it with
    /// one `acc_`.
    #[test]
    fn account_ids_take_the_acc_prefix_the_api_writes() {
        let (account, sub) = (format_id(ACCOUNT), format_id(SUB));
        for (given_account, given_sub) in [
            (account.clone(), sub.clone()),
            (format!("acc_{account}"), format!("acc_{sub}")),
        ] {
            let client = client(Some(given_account.clone()), Some(given_sub.clone()));
            let ctx = &client.sub_accounts.ctx;
            let at = format!("{given_account:?} / {given_sub:?}");
            assert_eq!(resolve_account_id(ctx, None).unwrap(), account, "{at}");
            assert_eq!(
                resolve_account_channel_id(ctx, None).unwrap(),
                format!("acc_{account}"),
                "{at}"
            );
            for explicit in [format_id(9), format!("acc_{}", format_id(9))] {
                assert_eq!(
                    resolve_account_id(ctx, Some(&explicit)).unwrap(),
                    format_id(9),
                    "{explicit}"
                );
                assert_eq!(
                    resolve_account_channel_id(ctx, Some(&explicit)).unwrap(),
                    format!("acc_{}", format_id(9)),
                    "{explicit}"
                );
            }
            assert_eq!(
                resolve_subaccount(ctx, SubAccountScope::Default).unwrap(),
                Some(SUB),
                "{at}"
            );
            let mut held = HeldRule::default();
            assert_eq!(
                resolve_write_subaccount(ctx, SubAccountScope::Default, &mut held).unwrap(),
                Some(SUB),
                "{at}"
            );
            assert!(!held.is_holding(), "{at}");
            assert_eq!(
                resolve_handler_subaccount(ctx, SubAccountScope::Default, "MALFORMED").unwrap(),
                SUB,
                "{at}"
            );
        }
    }

    /// Only the exact lower-case `acc_`, once, before a base58 ID is taken:
    /// any other spelling is refused, given or configured, as before.
    #[test]
    fn other_account_id_spellings_stay_refused() {
        let id = format_id(ACCOUNT);
        for raw in [
            "acc_".to_owned(),
            format!("acc_acc_{id}"),
            format!("ACC_{id}"),
            format!("Acc_{id}"),
            format!(" acc_{id}"),
            format!("acc_{id} "),
            format!("acc_ {id}"),
        ] {
            let at = format!("{raw:?}");
            let given = client(None, None);
            let err = resolve_account_channel_id(&given.sub_accounts.ctx, Some(&raw)).unwrap_err();
            assert!(matches!(err, Error::Validation(_)), "{at}: {err:?}");

            let configured = client(Some(raw.clone()), Some(raw.clone()));
            let ctx = &configured.sub_accounts.ctx;
            let err = resolve_account_channel_id(ctx, None).unwrap_err();
            assert!(matches!(err, Error::Validation(_)), "{at}: {err:?}");
            let err = resolve_subaccount(ctx, SubAccountScope::Default).unwrap_err();
            assert!(matches!(err, Error::Validation(_)), "{at}: {err:?}");
            let mut held = HeldRule::default();
            let err =
                resolve_write_subaccount(ctx, SubAccountScope::Default, &mut held).unwrap_err();
            assert!(matches!(err, Error::Validation(_)), "{at}: {err:?}");
            let err =
                resolve_handler_subaccount(ctx, SubAccountScope::Default, "MALFORMED").unwrap_err();
            assert_eq!(err.auth_error_code(), Some("MALFORMED"), "{at}: {err:?}");
        }
    }
}
