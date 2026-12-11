//! The refusal a request with several mistakes gets before sending.
//!
//! The server answers the first mistake in its own order, with that
//! mistake's code. It runs request validation first (a message's own rules,
//! then its oneofs, then its fields in declaration order, item by item) and
//! takes the code of the first violation only; it then authorizes the
//! sub-account; then its handler checks the rest in its own order. The SDK
//! holds each mistake that could reach the wire at its [`Stage`] and rank in
//! that order and answers the first one held. A mistake that cannot be put
//! on the wire (a label, an ID that does not decode) keeps its own code and
//! is held where its field ranks. No refusal is chosen by its text: the
//! signal is the error's kind and the stage it is held at.

use crate::errors::{Error, Result};

/// Where a mistake falls in the order the server names it within its
/// [`Stage`], lowest first.
pub(crate) type Rank = (usize, usize, usize);

/// A mistake's place in the server's order: its stage, then its rank.
pub(crate) type Place = (Stage, Rank);

/// The step of the server's checks that refuses a mistake.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Stage {
    /// Request validation, the request's schema.
    Schema,
    /// The sub-account's authorization, right after the schema.
    Account,
    /// A check the schema allows, which the handler makes after the
    /// sub-account: a pair lookup, or a rule only the handler knows.
    Handler,
}

/// A refusal raised before sending with a code of the contract.
pub(crate) fn is_coded_refusal(err: &Error) -> bool {
    matches!(err, Error::Api { answer: None, .. })
}

/// Whether `err` is a refusal with no precise code, which request validation
/// answers only when no violation with a precise code comes with it.
fn is_generic(err: &Error) -> bool {
    matches!(err, Error::Api { code, answer: None, .. } if code == "ERROR_CODE_VALIDATION_ERROR")
}

/// The mistake of a request that the server names first, held while the
/// other checks run.
#[derive(Debug, Default)]
pub(crate) struct HeldRule {
    held: Option<(Stage, Rank, Error)>,
    precise_first: bool,
}

impl HeldRule {
    /// A [`HeldRule`] for a request whose schema refusal the server codes
    /// with its first violation that has a precise code: the Orders API's
    /// request validation, which answers `ERROR_CODE_VALIDATION_ERROR` only
    /// when none of its violations has one. Among the schema's mistakes, one
    /// with a precise code answers before every one coded
    /// `ERROR_CODE_VALIDATION_ERROR`; each kind in the schema's order.
    pub(crate) fn precise_first() -> Self {
        Self {
            held: None,
            precise_first: true,
        }
    }

    /// Where `err`, held at `rank` of `stage`, falls in the server's order.
    fn order(&self, stage: Stage, rank: Rank, err: &Error) -> (Stage, bool, Rank) {
        let generic = self.precise_first && stage == Stage::Schema && is_generic(err);
        (stage, generic, rank)
    }

    /// Hold `err`, a mistake of the request's schema, at `rank`, unless a
    /// mistake the server names earlier is held.
    pub(crate) fn hold(&mut self, rank: Rank, err: Error) {
        self.hold_in(Stage::Schema, rank, err);
    }

    /// Hold `err` at `rank` of `stage`, unless a mistake the server names
    /// earlier is held.
    pub(crate) fn hold_in(&mut self, stage: Stage, rank: Rank, err: Error) {
        let earlier = self
            .held
            .as_ref()
            .is_none_or(|(held_stage, held, held_err)| {
                self.order(stage, rank, &err) < self.order(*held_stage, *held, held_err)
            });
        if earlier {
            self.held = Some((stage, rank, err));
        }
    }

    /// Hold `err` at `place`.
    pub(crate) fn hold_at(&mut self, (stage, rank): Place, err: Error) {
        self.hold_in(stage, rank, err);
    }

    /// [`Self::note`] at `place`.
    pub(crate) fn note_at<T>(
        &mut self,
        (stage, rank): Place,
        result: Result<T>,
    ) -> Result<Option<T>> {
        self.note_in(stage, rank, result)
    }

    /// Hold the refusal of a sub-account of 0, which the server makes after
    /// the request's schema and before its handler's checks.
    pub(crate) fn hold_account(&mut self, err: Error) {
        self.hold_in(Stage::Account, (0, 0, 0), err);
    }

    /// `result`'s value, or `None` with its coded refusal held at `rank` of
    /// the schema; any other error, which the server has no counterpart of,
    /// is returned.
    pub(crate) fn note<T>(&mut self, rank: Rank, result: Result<T>) -> Result<Option<T>> {
        self.note_in(Stage::Schema, rank, result)
    }

    /// [`Self::note`] at `rank` of `stage`.
    pub(crate) fn note_in<T>(
        &mut self,
        stage: Stage,
        rank: Rank,
        result: Result<T>,
    ) -> Result<Option<T>> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(err) if is_coded_refusal(&err) => {
                self.hold_in(stage, rank, err);
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }

    /// Whether a mistake is held: the request is refused whatever else is
    /// checked.
    pub(crate) fn is_holding(&self) -> bool {
        self.held.is_some()
    }

    /// The held mistake, its stage and its rank, if any.
    pub(crate) fn into_inner(self) -> Option<(Stage, Rank, Error)> {
        self.held
    }

    /// The refusal of a request whose pair lookup failed with `err`: the
    /// server authorizes the sub-account and runs the schema before it looks
    /// the pair up, so a mistake held so far answers first, and `err`
    /// otherwise. Nothing stays held.
    pub(crate) fn after_lookup(&mut self, err: Error) -> Error {
        self.take_refusal().unwrap_or(err)
    }

    /// The held mistake's stage, if any.
    pub(crate) fn stage(&self) -> Option<Stage> {
        self.held.as_ref().map(|(stage, _, _)| *stage)
    }

    /// Take the held mistake's refusal, leaving nothing held.
    pub(crate) fn take_refusal(&mut self) -> Option<Error> {
        self.held.take().map(|(_, _, held)| held)
    }

    /// The outcome of a request checked with `self` holding its mistakes. A
    /// coded refusal that was not held answers as it was found: its check
    /// runs where the server's order puts it. An uncoded refusal, the SDK's
    /// own, answers before a held sub-account; any other held mistake
    /// answers before it.
    pub(crate) fn settle<T>(self, result: Result<T>) -> Result<T> {
        match (result, self.held) {
            (Err(err), _) if is_coded_refusal(&err) => Err(err),
            (Err(err), Some((Stage::Account, _, _))) => Err(err),
            (_, Some((_, _, held))) => Err(held),
            (result, None) => result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn coded(code: &str) -> Error {
        Error::Api {
            message: code.to_owned(),
            code: code.to_owned(),
            metadata: Vec::new(),
            violations: Vec::new(),
            answer: None,
        }
    }

    fn rule(path: &str) -> Error {
        crate::services::violation_text::rule_refusal(path, "rule", path, path)
    }

    fn path(err: &Error) -> &str {
        match err {
            Error::Api { violations, .. } => &violations[0].field_path,
            _ => "",
        }
    }

    #[test]
    fn the_earliest_held_mistake_answers_whatever_its_code() {
        let mut held = HeldRule::default();
        held.hold((0, 1, 0), coded("ERROR_CODE_BAD_PRICE"));
        held.hold((0, 0, 3), rule("earlier"));
        held.hold((0, 0, 3), rule("same rank, held second"));
        assert_eq!(path(&held.settle(Ok(())).unwrap_err()), "earlier");

        let mut held = HeldRule::default();
        held.hold((0, 1, 0), rule("later"));
        assert_eq!(
            held.note::<()>((0, 0, 0), Err(coded("ERROR_CODE_BAD_QTY")))
                .unwrap(),
            None
        );
        assert!(matches!(
            held.settle(Ok(())),
            Err(Error::Api { code, .. }) if code == "ERROR_CODE_BAD_QTY"
        ));
    }

    #[test]
    fn a_precise_code_answers_before_the_schemas_generic_rules() {
        let mut held = HeldRule::precise_first();
        held.hold((0, 0, 0), rule("generic"));
        held.hold((0, 0, 5), coded("ERROR_CODE_BAD_PRICE"));
        held.hold((0, 0, 9), coded("ERROR_CODE_BAD_QTY"));
        assert!(matches!(
            std::mem::take(&mut held).settle(Ok(())),
            Err(Error::Api { code, .. }) if code == "ERROR_CODE_BAD_PRICE"
        ));
        // Of the generic rules alone, the first; after the schema, the
        // stages' order.
        let mut held = HeldRule::precise_first();
        held.hold((0, 0, 3), rule("later"));
        held.hold((0, 0, 1), rule("first"));
        held.hold_in(Stage::Handler, (0, 0, 0), coded("ERROR_CODE_BAD_PRICE"));
        assert_eq!(path(&held.settle(Ok(())).unwrap_err()), "first");
        // Without it, the first in the schema's order, whatever its code.
        let mut held = HeldRule::default();
        held.hold((0, 0, 0), rule("generic"));
        held.hold((0, 0, 5), coded("ERROR_CODE_BAD_PRICE"));
        assert_eq!(path(&held.settle(Ok(())).unwrap_err()), "generic");
    }

    #[test]
    fn the_sub_account_answers_after_the_schema_and_before_the_handler() {
        let mut held = HeldRule::default();
        held.hold_in(
            Stage::Handler,
            (0, 0, 0),
            coded("ERROR_CODE_FEE_ASSET_NOT_ALLOWED"),
        );
        held.hold_account(Error::validation("subaccount"));
        assert!(matches!(
            std::mem::take(&mut held).settle(Ok(())),
            Err(Error::Validation(message)) if message == "subaccount"
        ));
        held.hold_account(Error::validation("subaccount"));
        held.hold((9, 9, 9), rule("schema"));
        assert_eq!(
            path(&std::mem::take(&mut held).settle(Ok(())).unwrap_err()),
            "schema"
        );
        // A pair lookup's failure answers after anything held, and alone.
        held.hold_account(Error::validation("subaccount"));
        assert!(matches!(
            held.after_lookup(coded("ERROR_CODE_UNKNOWN_SYMBOL")),
            Error::Validation(message) if message == "subaccount"
        ));
        assert!(matches!(
            held.after_lookup(coded("ERROR_CODE_UNKNOWN_SYMBOL")),
            Error::Api { code, .. } if code == "ERROR_CODE_UNKNOWN_SYMBOL"
        ));
        // The SDK's own uncoded refusal answers before the sub-account.
        held.hold_account(Error::validation("subaccount"));
        assert!(matches!(
            std::mem::take(&mut held).settle::<()>(Err(Error::validation("sdk"))),
            Err(Error::Validation(message)) if message == "sdk"
        ));
    }

    #[test]
    fn an_unheld_code_answers_where_found_and_an_uncoded_refusal_last() {
        let mut held = HeldRule::default();
        assert_eq!(held.note((0, 0, 0), Ok(7)).unwrap(), Some(7));
        assert_eq!(held.note::<()>((0, 0, 1), Err(rule("held"))).unwrap(), None);
        assert!(
            held.note::<()>((0, 0, 2), Err(Error::validation("x")))
                .is_err()
        );
        assert_eq!(
            path(&held.settle::<()>(Err(Error::validation("x"))).unwrap_err()),
            "held"
        );
        let mut held = HeldRule::default();
        held.hold((0, 0, 0), rule("held"));
        assert!(matches!(
            held.settle::<()>(Err(coded("ERROR_CODE_INVALID_SIDE"))),
            Err(Error::Api { code, .. }) if code == "ERROR_CODE_INVALID_SIDE"
        ));
        let none = HeldRule::default();
        assert!(matches!(
            none.settle::<()>(Err(Error::validation("x"))),
            Err(Error::Validation(_))
        ));
    }
}
