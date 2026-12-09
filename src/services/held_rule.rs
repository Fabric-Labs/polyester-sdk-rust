//! The refusal a request with several mistakes gets before sending.
//!
//! The server answers the first mistake in its own order, with that
//! mistake's code: request validation runs first (a message's own rules,
//! then its oneofs, then its fields in declaration order, item by item), then
//! the handler's checks in the handler's order, and the code comes from the
//! first violation only. The SDK holds each mistake that could reach the wire
//! at its rank in that order and answers the first one held. A mistake that
//! cannot be put on the wire (a label, a value finer than its scale, a market
//! name) has no place in that order: it keeps its own refusal where it is
//! found. No refusal is chosen by its text: the signal is the error's kind
//! and where it was raised.

use crate::errors::{Error, Result};

/// Where a mistake falls in the order the server names it, lowest first.
pub(crate) type Rank = (usize, usize, usize);

/// A refusal raised before sending with a code of the contract.
fn is_coded_refusal(err: &Error) -> bool {
    matches!(err, Error::Api { answer: None, .. })
}

/// The mistake of a request that the server names first, held while the
/// other checks run.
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

    /// `result`'s value, or `None` with its coded refusal held at `rank`; any
    /// other error, which the server has no counterpart of, is returned.
    pub(crate) fn note<T>(&mut self, rank: Rank, result: Result<T>) -> Result<Option<T>> {
        match result {
            Ok(value) => Ok(Some(value)),
            Err(err) if is_coded_refusal(&err) => {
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

    /// The outcome of a request checked with `self` holding its mistakes. A
    /// coded refusal that was not held, of a mistake that cannot be put on
    /// the wire, answers where it was found; otherwise the held mistake
    /// answers, then any uncoded refusal.
    pub(crate) fn settle<T>(self, result: Result<T>) -> Result<T> {
        match (result, self.0) {
            (Err(err), _) if is_coded_refusal(&err) => Err(err),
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
