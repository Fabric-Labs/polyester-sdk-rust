//! Dry runs are sent as JSON whatever the configured wire format.
//!
//! A server older than a request's `dry_run` field drops the field from a
//! binary request, as protobuf does with any field it does not know, and
//! makes the change the caller only asked about. It refuses a JSON request
//! that names a field it does not know, having changed nothing.

use crate::errors::Error;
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
/// write, such as some field mask paths, does not fail a binary request. A
/// request that cannot be read counts as a dry run, so that none is ever sent
/// in binary.
pub(crate) fn is_set<M: Serialize>(request: &M) -> bool {
    request.serialize(Probe).unwrap_or(true)
}

/// The refusal of a dry run that cannot be written as JSON, made before
/// sending: in binary, a server that does not know the field would make the
/// change.
pub(crate) fn unsendable(err: &ConnectError) -> Error {
    Error::validation(format!(
        "the dry run could not be sent safely and nothing was sent: a dry run is only sent as \
         JSON, and this request cannot be written as JSON ({err})"
    ))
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
/// [`is_set`] reads as true.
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
    use crate::auth::Credentials;
    use crate::proto::auth::v1::UpdateApiKeyRequest;
    use crate::proto::orders::v1::{
        CancelAllOrdersRequest, CancelOrderRequest, CancelOrderResponse, DryRunResult,
        cancel_order_request,
    };
    use crate::proto::triggers::v1::ModifyTriggerRequest;
    use crate::transport::{Config, Factory, WireFormat};
    use buffa::Message;
    use buffa_types::google::protobuf::FieldMask;
    use connectrpc::client::UnaryResponse;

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

    /// A trigger modification that also has a field mask, which none of the
    /// generated dry-run requests has: the mask's path has no JSON form.
    #[derive(Clone, Default, PartialEq, serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct MaskedModify {
        update_mask: FieldMask,
        dry_run: bool,
        #[serde(skip)]
        inner: ModifyTriggerRequest,
    }

    buffa::impl_default_instance!(MaskedModify);

    impl Message for MaskedModify {
        fn compute_size(&self, cache: &mut buffa::SizeCache) -> u32 {
            self.inner.compute_size(cache)
        }

        fn write_to(&self, cache: &mut buffa::SizeCache, buf: &mut impl bytes::BufMut) {
            self.inner.write_to(cache, buf);
        }

        fn merge_field(
            &mut self,
            tag: buffa::encoding::Tag,
            buf: &mut impl bytes::Buf,
            ctx: buffa::DecodeContext<'_>,
        ) -> Result<(), buffa::DecodeError> {
            self.inner.merge_field(tag, buf, ctx)
        }

        fn clear(&mut self) {
            *self = Self::default();
        }
    }

    fn masked_modify(dry_run: bool) -> MaskedModify {
        MaskedModify {
            update_mask: FieldMask {
                paths: vec!["limit_24h".into()],
                ..Default::default()
            },
            dry_run,
            inner: ModifyTriggerRequest {
                trigger_id: 9,
                dry_run,
                ..Default::default()
            },
        }
    }

    fn factory(wire_format: WireFormat) -> Factory {
        let key = "0123456789abcdef".repeat(4);
        let config = Config {
            wire_format,
            ..Default::default()
        };
        Factory::new(config, Some(Credentials::new("ak_test", &key).unwrap())).unwrap()
    }

    const MODIFY: &str = "/triggers.v1.TriggersService/ModifyTrigger";

    /// A dry run JSON cannot represent is refused here, on either wire
    /// format, and never handed to the client that would send it.
    #[tokio::test]
    async fn a_dry_run_json_cannot_write_is_refused_and_not_sent() {
        for wire in [WireFormat::Binary, WireFormat::Json] {
            let mut sent = false;
            let err = crate::services::unary::await_auth(
                &factory(wire),
                MODIFY,
                masked_modify(true),
                |_, _| {
                    sent = true;
                    std::future::ready(Err::<UnaryResponse<()>, _>(ConnectError::internal("sent")))
                },
            )
            .await
            .map(|_| ())
            .unwrap_err();
            assert!(!sent, "{wire:?}: {err:?}");
            assert!(matches!(err, Error::Validation(_)), "{wire:?}: {err:?}");
            let message = err.to_string();
            for part in ["dry run could not be sent safely", "nothing was sent"] {
                assert!(message.contains(part), "{wire:?}: {message}");
            }
            assert!(!err.is_retryable(), "{wire:?}");
            assert!(!err.mutation_outcome_unknown(), "{wire:?}");
            assert!(err.answer().is_none(), "{wire:?}");
        }
    }

    /// The same request without `dry_run` keeps the binary format.
    #[test]
    fn a_request_json_cannot_write_that_is_no_dry_run_stays_binary() {
        let factory = factory(WireFormat::Binary);
        let request = masked_modify(false);
        assert_eq!(factory.wire_format_for(&request), WireFormat::Binary);
        assert_eq!(
            factory.request_body(&request).unwrap(),
            request.encode_to_bytes()
        );
        assert!(factory.sign_options(MODIFY, &request).is_ok());
    }

    /// A `dry_run` whose value cannot be read counts as set, so it is never
    /// sent in binary.
    #[test]
    fn an_unreadable_dry_run_counts_as_set() {
        struct Unreadable;
        impl Serialize for Unreadable {
            fn serialize<S: Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
                Err(S::Error::custom("unreadable"))
            }
        }
        #[derive(serde::Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Request {
            dry_run: Unreadable,
        }
        assert!(is_set(&Request {
            dry_run: Unreadable
        }));
    }
}
