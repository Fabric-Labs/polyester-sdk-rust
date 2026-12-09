//! The refusal a request with several mistakes gets before sending.
//!
//! A mistake that a specific code of the contract names is answered before
//! any mistake that only a validation rule names
//! (`ERROR_CODE_VALIDATION_ERROR`). Those are held as the checks run, and the
//! first of them in the server's order is answered only when no check with a
//! specific code refuses the request. No refusal is chosen by its text: the
//! signal is the error's code.

use crate::errors::{Error, Result};

const VALIDATION_ERROR: &str = "ERROR_CODE_VALIDATION_ERROR";

/// Where a validation-rule mistake falls in the order the server names it,
/// lowest first: request validation runs a message's own rules, then its
/// oneofs, then its fields in declaration order, item by item.
pub(crate) type Rank = (usize, usize, usize);

/// A refusal raised before sending for a mistake only a validation rule
/// names.
fn is_rule_refusal(err: &Error) -> bool {
    matches!(err, Error::Api { code, answer: None, .. } if code == VALIDATION_ERROR)
}

/// A refusal raised before sending with a specific code of the contract.
fn is_specific_refusal(err: &Error) -> bool {
    matches!(err, Error::Api { code, answer: None, .. } if code != VALIDATION_ERROR)
}

/// The validation-rule mistake of a request that the server names first,
/// held while the other checks run.
#[derive(Debug, Default)]
pub(crate) struct HeldRule(Option<(Rank, Error)>);

impl HeldRule {
    /// Hold `err` at `rank`, unless a mistake the server names earlier is
    /// held.
    pub(crate) fn hold(&mut self, rank: Rank, err: Error) {
        if self.0.as_ref().is_none_or(|(held, _)| rank < *held) {
            self.0 = Some((rank, err));
        }
    }

    /// `result`'s value, or `None` with its error held at `rank` when only a
    /// validation rule names it; any other error is returned.
    pub(crate) fn note<T>(&mut self, rank: Rank, result: Result<T>) -> Result<Option<T>> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(err) if is_rule_refusal(&err) => {
                self.hold(rank, err);
                Ok(None)
            }
            Err(err) => Err(err),
        }
    }

    /// Whether a mistake is held: the request is refused whatever else is
    /// checked.
    pub(crate) fn is_holding(&self) -> bool {
        self.0.is_some()
    }

    /// The held mistake and its rank, if any.
    pub(crate) fn into_inner(self) -> Option<(Rank, Error)> {
        self.0
    }

    /// The outcome of a request checked with `self` holding its
    /// validation-rule mistakes: a refusal with a specific code first, then
    /// the held mistake, then any other refusal.
    pub(crate) fn settle<T>(self, result: Result<T>) -> Result<T> {
        match (result, self.0) {
            (Err(err), _) if is_specific_refusal(&err) => Err(err),
            (_, Some((_, held))) => Err(held),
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
        Error::rule_refusal(path, "rule", path)
    }

    fn path(err: &Error) -> &str {
        match err {
            Error::Api { violations, .. } => &violations[0].field_path,
            _ => "",
        }
    }

    #[test]
    fn a_specific_code_wins_then_the_earliest_held_mistake() {
        let mut held = HeldRule::default();
        held.hold((0, 1, 0), rule("later"));
        held.hold((0, 0, 3), rule("earlier"));
        held.hold((0, 0, 3), rule("same rank, held second"));
        let err = HeldRule(held.0.take()).settle::<()>(Err(coded("ERROR_CODE_BAD_PRICE")));
        assert!(matches!(&err, Err(Error::Api { code, .. }) if code == "ERROR_CODE_BAD_PRICE"));

        let mut held = HeldRule::default();
        held.hold((0, 1, 0), rule("later"));
        held.hold((0, 0, 3), rule("earlier"));
        assert_eq!(path(&held.settle(Ok(())).unwrap_err()), "earlier");
    }

    #[test]
    fn a_held_mistake_answers_before_an_uncoded_refusal() {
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
        let none = HeldRule::default();
        assert!(matches!(
            none.settle::<()>(Err(Error::validation("x"))),
            Err(Error::Validation(_))
        ));
    }
}
