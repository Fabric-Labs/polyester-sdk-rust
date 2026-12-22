//! Dry runs are sent as JSON whatever the configured wire format.
//!
//! A server older than a request's `dry_run` field drops the field from a
//! binary request, as protobuf does with any field it does not know, and
//! makes the change the caller only asked about. It refuses a JSON request
//! that names a field it does not know, having changed nothing.

use connectrpc::{ConnectError, ErrorCode};
use serde::ser::{Error as _, Impossible, Serialize, SerializeMap, SerializeStruct, Serializer};

/// The ProtoJSON name of the field.
const FIELD: &str = "dryRun";

/// Whether `request` has a `dry_run` field of its own that is true.
///
/// The generated messages carry no descriptors, but each one serializes its
/// fields by name, so a request that gains `dry_run` needs no entry anywhere.
/// Only that field's value is read: the same name inside another field, such
/// as a free-form JSON object, does not count, and a field ProtoJSON cannot
/// write, such as some field mask paths, does not fail a binary request.
pub(crate) fn is_set<M: Serialize>(request: &M) -> bool {
    request.serialize(Probe).unwrap_or(false)
}

/// `err`, saying that nothing was applied when it is the refusal of a dry run
/// by a server that does not know the field. A request names the field only
/// when it is a dry run, as ProtoJSON leaves a false one out.
pub(crate) fn explain_refusal(mut err: ConnectError) -> ConnectError {
    if err.code == ErrorCode::InvalidArgument
        && let Some(message) = &mut err.message
        && message.contains(r#"unknown field "dryRun""#)
    {
        *message = format!(
            "the server did not accept the dry run and nothing was applied: it does not support a \
             dry run of this call ({message})"
        );
    }
    err
}

/// Reads a message as whether it sets [`FIELD`], a field name as whether it is
/// [`FIELD`], and a boolean as itself. Anything else is an error, which
/// [`is_set`] reads as false.
struct Probe;

type ProbeError = serde::de::value::Error;

fn unread<T>() -> Result<T, ProbeError> {
    Err(ProbeError::custom("not a dry_run field"))
}

/// The answer so far, over a message's fields. A message serializes as a
/// struct, or as a map when it has a oneof.
#[derive(Default)]
struct Fields {
    dry_run: bool,
    /// Whether the map key just read is [`FIELD`].
    at_field: bool,
}

impl SerializeStruct for Fields {
    type Ok = bool;
    type Error = ProbeError;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        key: &'static str,
        value: &T,
    ) -> Result<(), ProbeError> {
        if key == FIELD {
            self.dry_run = value.serialize(Probe)?;
        }
        Ok(())
    }

    fn end(self) -> Result<bool, ProbeError> {
        Ok(self.dry_run)
    }
}

impl SerializeMap for Fields {
    type Ok = bool;
    type Error = ProbeError;

    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), ProbeError> {
        self.at_field = key.serialize(Probe)?;
        Ok(())
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), ProbeError> {
        if self.at_field {
            self.dry_run = value.serialize(Probe)?;
        }
        Ok(())
    }

    fn end(self) -> Result<bool, ProbeError> {
        Ok(self.dry_run)
    }
}

/// The [`Serializer`] methods for what [`Probe`] does not read.
macro_rules! unread {
    ($($method:ident($($arg:ty),*) -> $ok:ty;)*) => {
        $(fn $method(self, $(_: $arg),*) -> Result<$ok, ProbeError> {
            unread()
        })*
    };
}

impl Serializer for Probe {
    type Ok = bool;
    type Error = ProbeError;
    type SerializeMap = Fields;
    type SerializeStruct = Fields;
    type SerializeSeq = Impossible<bool, ProbeError>;
    type SerializeTuple = Impossible<bool, ProbeError>;
    type SerializeTupleStruct = Impossible<bool, ProbeError>;
    type SerializeTupleVariant = Impossible<bool, ProbeError>;
    type SerializeStructVariant = Impossible<bool, ProbeError>;

    fn serialize_bool(self, value: bool) -> Result<bool, ProbeError> {
        Ok(value)
    }

    fn serialize_str(self, value: &str) -> Result<bool, ProbeError> {
        Ok(value == FIELD)
    }

    fn serialize_map(self, _: Option<usize>) -> Result<Fields, ProbeError> {
        Ok(Fields::default())
    }

    fn serialize_struct(self, _: &'static str, _: usize) -> Result<Fields, ProbeError> {
        Ok(Fields::default())
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<bool, ProbeError> {
        value.serialize(self)
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<bool, ProbeError> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
        _: &T,
    ) -> Result<bool, ProbeError> {
        unread()
    }

    unread! {
        serialize_i8(i8) -> bool;
        serialize_i16(i16) -> bool;
        serialize_i32(i32) -> bool;
        serialize_i64(i64) -> bool;
        serialize_u8(u8) -> bool;
        serialize_u16(u16) -> bool;
        serialize_u32(u32) -> bool;
        serialize_u64(u64) -> bool;
        serialize_f32(f32) -> bool;
        serialize_f64(f64) -> bool;
        serialize_char(char) -> bool;
        serialize_bytes(&[u8]) -> bool;
        serialize_none() -> bool;
        serialize_unit() -> bool;
        serialize_unit_struct(&'static str) -> bool;
        serialize_unit_variant(&'static str, u32, &'static str) -> bool;
        serialize_seq(Option<usize>) -> Self::SerializeSeq;
        serialize_tuple(usize) -> Self::SerializeTuple;
        serialize_tuple_struct(&'static str, usize) -> Self::SerializeTupleStruct;
        serialize_tuple_variant(&'static str, u32, &'static str, usize) -> Self::SerializeTupleVariant;
        serialize_struct_variant(&'static str, u32, &'static str, usize) -> Self::SerializeStructVariant;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::auth::v1::UpdateApiKeyRequest;
    use crate::proto::orders::v1::{
        CancelAllOrdersRequest, CancelOrderRequest, CancelOrderResponse, DryRunResult,
        cancel_order_request,
    };
    use buffa_types::google::protobuf::FieldMask;

    #[test]
    fn only_a_true_dry_run_field_counts() {
        // With and without a oneof, which serialize differently.
        for dry_run in [true, false] {
            assert_eq!(
                is_set(&CancelOrderRequest {
                    key: Some(cancel_order_request::Key::OrderId(42)),
                    dry_run,
                    ..Default::default()
                }),
                dry_run
            );
            assert_eq!(
                is_set(&CancelAllOrdersRequest {
                    dry_run,
                    ..Default::default()
                }),
                dry_run
            );
        }
        // A string that spells the field, and a field whose name starts so.
        assert!(!is_set(&CancelOrderRequest {
            key: Some(cancel_order_request::Key::ClientOrderId(
                r#""dryRun":true"#.into()
            )),
            ..Default::default()
        }));
        assert!(!is_set(&CancelOrderResponse {
            dry_run_result: DryRunResult::default().into(),
            ..Default::default()
        }));
    }

    #[test]
    fn a_field_of_another_message_does_not_count() {
        #[derive(serde::Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Outer {
            manifest: serde_json::Value,
            dry_run: bool,
        }
        let outer = |dry_run: bool| Outer {
            manifest: serde_json::json!({"dryRun": !dry_run}),
            dry_run,
        };
        assert!(!is_set(&outer(false)));
        assert!(is_set(&outer(true)));
    }

    #[test]
    fn a_field_json_cannot_write_is_not_read() {
        let request = UpdateApiKeyRequest {
            update_mask: FieldMask {
                paths: vec!["limit_24h".into()],
                ..Default::default()
            }
            .into(),
            ..Default::default()
        };
        assert!(serde_json::to_vec(&request).is_err());
        assert!(!is_set(&request));
    }

    #[test]
    fn only_an_unknown_dry_run_refusal_is_explained() {
        let message = |code, text: &str| {
            explain_refusal(ConnectError::new(code, text))
                .message
                .unwrap()
        };
        let unknown = r#"unmarshal message: unknown field "dryRun""#;
        let explained = message(ErrorCode::InvalidArgument, unknown);
        assert!(explained.contains("nothing was applied"), "{explained}");
        assert!(explained.contains(unknown), "{explained}");
        assert_eq!(message(ErrorCode::Unavailable, unknown), unknown);
        for other in [
            r#"unmarshal message: unknown field "side""#,
            "The trigger modification names an unknown field.",
            "bad qty",
        ] {
            assert_eq!(message(ErrorCode::InvalidArgument, other), other);
        }
    }
}
