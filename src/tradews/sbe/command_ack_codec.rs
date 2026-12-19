use super::*;

pub use decoder::CommandAckDecoder;
pub use encoder::CommandAckEncoder;

pub use super::SBE_SCHEMA_ID;
pub use super::SBE_SCHEMA_VERSION;
pub use super::SBE_SEMANTIC_VERSION;

pub const SBE_BLOCK_LENGTH: u16 = 104;
pub const SBE_TEMPLATE_ID: u16 = 20;

pub mod encoder {
    use super::*;
    use message_header_codec::*;

    #[derive(Debug, Default)]
    pub struct CommandAckEncoder<'a> {
        buf: WriteBuf<'a>,
        initial_offset: usize,
        offset: usize,
        limit: usize,
    }

    impl<'a> Writer<'a> for CommandAckEncoder<'a> {
        #[inline]
        fn get_buf_mut(&mut self) -> &mut WriteBuf<'a> {
            &mut self.buf
        }
    }

    impl<'a> Encoder<'a> for CommandAckEncoder<'a> {
        #[inline]
        fn get_limit(&self) -> usize {
            self.limit
        }

        #[inline]
        fn set_limit(&mut self, limit: usize) {
            self.limit = limit;
        }
    }

    impl<'a> CommandAckEncoder<'a> {
        pub fn wrap(mut self, buf: WriteBuf<'a>, offset: usize) -> Self {
            let limit = offset + SBE_BLOCK_LENGTH as usize;
            self.buf = buf;
            self.initial_offset = offset;
            self.offset = offset;
            self.limit = limit;
            self
        }

        #[inline]
        pub fn encoded_length(&self) -> usize {
            self.limit - self.offset
        }

        pub fn header(self, offset: usize) -> MessageHeaderEncoder<Self> {
            let mut header = MessageHeaderEncoder::default().wrap(self, offset);
            header.block_length(SBE_BLOCK_LENGTH);
            header.template_id(SBE_TEMPLATE_ID);
            header.schema_id(SBE_SCHEMA_ID);
            header.version(SBE_SCHEMA_VERSION);
            header
        }

        /// primitive field 'seq'
        /// - min value: 0
        /// - max value: -2
        /// - null value: 0xffffffffffffffff_u64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 0
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn seq(&mut self, value: u64) {
            let offset = self.offset;
            self.get_buf_mut().put_u64_at(offset, value);
        }

        /// primitive field 'correlationId'
        /// - min value: 0
        /// - max value: -2
        /// - null value: 0xffffffffffffffff_u64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 8
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn correlation_id(&mut self, value: u64) {
            let offset = self.offset + 8;
            self.get_buf_mut().put_u64_at(offset, value);
        }

        /// REQUIRED enum
        #[inline]
        pub fn command_type(&mut self, value: command_type::CommandType) {
            let offset = self.offset + 16;
            self.get_buf_mut().put_u8_at(offset, value as u8)
        }

        /// primitive field 'orderId'
        /// - min value: 1
        /// - max value: -2
        /// - null value: 0x0_u64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 17
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn order_id(&mut self, value: u64) {
            let offset = self.offset + 17;
            self.get_buf_mut().put_u64_at(offset, value);
        }

        /// primitive field 'symbolId'
        /// - min value: 1
        /// - max value: 4294967294
        /// - null value: 0x0_u32
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 25
        /// - encodedLength: 4
        /// - version: 0
        #[inline]
        pub fn symbol_id(&mut self, value: u32) {
            let offset = self.offset + 25;
            self.get_buf_mut().put_u32_at(offset, value);
        }

        /// primitive field 'tsNs'
        /// - min value: 0
        /// - max value: -2
        /// - null value: 0xffffffffffffffff_u64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 29
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn ts_ns(&mut self, value: u64) {
            let offset = self.offset + 29;
            self.get_buf_mut().put_u64_at(offset, value);
        }

        /// primitive field 'matchedOrders'
        /// - min value: 1
        /// - max value: 4294967294
        /// - null value: 0x0_u32
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 37
        /// - encodedLength: 4
        /// - version: 0
        #[inline]
        pub fn matched_orders(&mut self, value: u32) {
            let offset = self.offset + 37;
            self.get_buf_mut().put_u32_at(offset, value);
        }

        /// primitive field 'submittedCancels'
        /// - min value: 1
        /// - max value: 4294967294
        /// - null value: 0x0_u32
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 41
        /// - encodedLength: 4
        /// - version: 0
        #[inline]
        pub fn submitted_cancels(&mut self, value: u32) {
            let offset = self.offset + 41;
            self.get_buf_mut().put_u32_at(offset, value);
        }

        /// primitive field 'failedCancels'
        /// - min value: 1
        /// - max value: 4294967294
        /// - null value: 0x0_u32
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 45
        /// - encodedLength: 4
        /// - version: 0
        #[inline]
        pub fn failed_cancels(&mut self, value: u32) {
            let offset = self.offset + 45;
            self.get_buf_mut().put_u32_at(offset, value);
        }

        /// primitive field 'resolvedBaseQtyScaled'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 49
        /// - encodedLength: 8
        /// - version: 2
        #[inline]
        pub fn resolved_base_qty_scaled(&mut self, value: i64) {
            let offset = self.offset + 49;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        /// primitive field 'submittedQuoteQtyScaled'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 57
        /// - encodedLength: 8
        /// - version: 2
        #[inline]
        pub fn submitted_quote_qty_scaled(&mut self, value: i64) {
            let offset = self.offset + 57;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        /// primitive field 'cancelledOrdersTruncated'
        /// - min value: 0
        /// - max value: 254
        /// - null value: 0xff_u8
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 65
        /// - encodedLength: 1
        /// - version: 27
        #[inline]
        pub fn cancelled_orders_truncated(&mut self, value: u8) {
            let offset = self.offset + 65;
            self.get_buf_mut().put_u8_at(offset, value);
        }

        /// REQUIRED enum
        #[inline]
        pub fn listing_status(&mut self, value: cancel_all_listing_status::CancelAllListingStatus) {
            let offset = self.offset + 66;
            self.get_buf_mut().put_u8_at(offset, value as u8)
        }

        /// primitive field 'matchedTriggers'
        /// - min value: 1
        /// - max value: 4294967294
        /// - null value: 0x0_u32
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 67
        /// - encodedLength: 4
        /// - version: 50
        #[inline]
        pub fn matched_triggers(&mut self, value: u32) {
            let offset = self.offset + 67;
            self.get_buf_mut().put_u32_at(offset, value);
        }

        /// REQUIRED enum
        #[inline]
        pub fn modify_action(&mut self, value: replace_action::ReplaceAction) {
            let offset = self.offset + 71;
            self.get_buf_mut().put_u8_at(offset, value as u8)
        }

        /// primitive field 'oldOrderId'
        /// - min value: 1
        /// - max value: -2
        /// - null value: 0x0_u64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 72
        /// - encodedLength: 8
        /// - version: 53
        #[inline]
        pub fn old_order_id(&mut self, value: u64) {
            let offset = self.offset + 72;
            self.get_buf_mut().put_u64_at(offset, value);
        }

        /// primitive field 'takeProfitTriggerId'
        /// - min value: 1
        /// - max value: -2
        /// - null value: 0x0_u64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 80
        /// - encodedLength: 8
        /// - version: 53
        #[inline]
        pub fn take_profit_trigger_id(&mut self, value: u64) {
            let offset = self.offset + 80;
            self.get_buf_mut().put_u64_at(offset, value);
        }

        /// primitive field 'stopLossTriggerId'
        /// - min value: 1
        /// - max value: -2
        /// - null value: 0x0_u64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 88
        /// - encodedLength: 8
        /// - version: 53
        #[inline]
        pub fn stop_loss_trigger_id(&mut self, value: u64) {
            let offset = self.offset + 88;
            self.get_buf_mut().put_u64_at(offset, value);
        }

        /// primitive field 'trailingStopTriggerId'
        /// - min value: 1
        /// - max value: -2
        /// - null value: 0x0_u64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 96
        /// - encodedLength: 8
        /// - version: 53
        #[inline]
        pub fn trailing_stop_trigger_id(&mut self, value: u64) {
            let offset = self.offset + 96;
            self.get_buf_mut().put_u64_at(offset, value);
        }

        /// GROUP ENCODER (id=13, description='For non-dry-run CANCEL_ALL_ORDERS, the orders whose cancellation was requested, at most 200, oldest first (the order in which they were created); when more were cancelled, the 200 oldest. Each order reports its final state in order events; empty for other commands and for a dry run, whatever listingStatus says. Resending the same correlationId and criteria within 120 seconds returns the original counts and timestamp without a listing, with listingStatus NOT_RETAINED_READ_OPEN_ORDERS, and requests no new cancellations. An initial non-dry-run response that left one of the 200 oldest matched orders uncancelled and requested the cancellation of an order past them is listed the same way, empty; one whose requested cancellations are all among the 200 oldest lists every one')
        #[inline]
        pub fn cancelled_orders_encoder(
            self,
            count: u16,
            cancelled_orders_encoder: CancelledOrdersEncoder<Self>,
        ) -> CancelledOrdersEncoder<Self> {
            cancelled_orders_encoder.wrap(self, count)
        }
    }

    #[derive(Debug, Default)]
    pub struct CancelledOrdersEncoder<P> {
        parent: Option<P>,
        count: u16,
        index: usize,
        offset: usize,
        initial_limit: usize,
    }

    impl<'a, P> Writer<'a> for CancelledOrdersEncoder<P>
    where
        P: Writer<'a> + Default,
    {
        #[inline]
        fn get_buf_mut(&mut self) -> &mut WriteBuf<'a> {
            if let Some(parent) = self.parent.as_mut() {
                parent.get_buf_mut()
            } else {
                panic!("parent was None")
            }
        }
    }

    impl<'a, P> Encoder<'a> for CancelledOrdersEncoder<P>
    where
        P: Encoder<'a> + Default,
    {
        #[inline]
        fn get_limit(&self) -> usize {
            self.parent.as_ref().expect("parent missing").get_limit()
        }

        #[inline]
        fn set_limit(&mut self, limit: usize) {
            self.parent
                .as_mut()
                .expect("parent missing")
                .set_limit(limit);
        }
    }

    impl<'a, P> CancelledOrdersEncoder<P>
    where
        P: Encoder<'a> + Default,
    {
        #[inline]
        pub fn wrap(mut self, mut parent: P, count: u16) -> Self {
            let initial_limit = parent.get_limit();
            parent.set_limit(initial_limit + 4);
            parent
                .get_buf_mut()
                .put_u16_at(initial_limit, Self::block_length());
            parent.get_buf_mut().put_u16_at(initial_limit + 2, count);
            self.parent = Some(parent);
            self.count = count;
            self.index = usize::MAX;
            self.offset = usize::MAX;
            self.initial_limit = initial_limit;
            self
        }

        #[inline]
        pub fn block_length() -> u16 {
            8
        }

        #[inline]
        pub fn parent(&mut self) -> SbeResult<P> {
            self.parent.take().ok_or(SbeErr::ParentNotSet)
        }

        /// will return Some(current index) when successful otherwise None
        #[inline]
        pub fn advance(&mut self) -> SbeResult<Option<usize>> {
            let index = self.index.wrapping_add(1);
            if index >= self.count as usize {
                return Ok(None);
            }
            if let Some(parent) = self.parent.as_mut() {
                self.offset = parent.get_limit();
                parent.set_limit(self.offset + Self::block_length() as usize);
                self.index = index;
                Ok(Some(index))
            } else {
                Err(SbeErr::ParentNotSet)
            }
        }

        /// primitive field 'orderId'
        /// - min value: 0
        /// - max value: -2
        /// - null value: 0xffffffffffffffff_u64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 0
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn order_id(&mut self, value: u64) {
            let offset = self.offset;
            self.get_buf_mut().put_u64_at(offset, value);
        }

        /// VAR_DATA ENCODER - character encoding: 'US-ASCII'
        #[inline]
        pub fn client_order_id(&mut self, value: &[u8]) {
            let limit = self.get_limit();
            let data_length = value.len();
            self.set_limit(limit + 4 + data_length);
            self.get_buf_mut().put_u32_at(limit, data_length as u32);
            self.get_buf_mut().put_slice_at(limit + 4, value);
        }
    }
} // end encoder

pub mod decoder {
    use super::*;
    use message_header_codec::*;

    #[derive(Clone, Copy, Debug, Default)]
    pub struct CommandAckDecoder<'a> {
        buf: ReadBuf<'a>,
        initial_offset: usize,
        offset: usize,
        limit: usize,
        pub acting_block_length: u16,
        pub acting_version: u16,
    }

    impl ActingVersion for CommandAckDecoder<'_> {
        #[inline]
        fn acting_version(&self) -> u16 {
            self.acting_version
        }
    }

    impl<'a> Reader<'a> for CommandAckDecoder<'a> {
        #[inline]
        fn get_buf(&self) -> &ReadBuf<'a> {
            &self.buf
        }
    }

    impl<'a> Decoder<'a> for CommandAckDecoder<'a> {
        #[inline]
        fn get_limit(&self) -> usize {
            self.limit
        }

        #[inline]
        fn set_limit(&mut self, limit: usize) {
            self.limit = limit;
        }
    }

    impl<'a> CommandAckDecoder<'a> {
        pub fn wrap(
            mut self,
            buf: ReadBuf<'a>,
            offset: usize,
            acting_block_length: u16,
            acting_version: u16,
        ) -> Self {
            let limit = offset + acting_block_length as usize;
            self.buf = buf;
            self.initial_offset = offset;
            self.offset = offset;
            self.limit = limit;
            self.acting_block_length = acting_block_length;
            self.acting_version = acting_version;
            self
        }

        #[inline]
        pub fn encoded_length(&self) -> usize {
            self.limit - self.offset
        }

        pub fn header(self, mut header: MessageHeaderDecoder<ReadBuf<'a>>, offset: usize) -> Self {
            debug_assert_eq!(SBE_TEMPLATE_ID, header.template_id());
            let acting_block_length = header.block_length();
            let acting_version = header.version();

            self.wrap(
                header.parent().unwrap(),
                offset + message_header_codec::ENCODED_LENGTH,
                acting_block_length,
                acting_version,
            )
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn seq(&self) -> u64 {
            self.get_buf().get_u64_at(self.offset)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn correlation_id(&self) -> u64 {
            self.get_buf().get_u64_at(self.offset + 8)
        }

        /// REQUIRED enum
        #[inline]
        pub fn command_type(&self) -> command_type::CommandType {
            self.get_buf().get_u8_at(self.offset + 16).into()
        }

        /// primitive field - 'OPTIONAL' { null_value: '0x0_u64' }
        #[inline]
        pub fn order_id(&self) -> Option<u64> {
            let value = self.get_buf().get_u64_at(self.offset + 17);
            if value == 0x0_u64 { None } else { Some(value) }
        }

        /// primitive field - 'OPTIONAL' { null_value: '0x0_u32' }
        #[inline]
        pub fn symbol_id(&self) -> Option<u32> {
            let value = self.get_buf().get_u32_at(self.offset + 25);
            if value == 0x0_u32 { None } else { Some(value) }
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn ts_ns(&self) -> u64 {
            self.get_buf().get_u64_at(self.offset + 29)
        }

        /// primitive field - 'OPTIONAL' { null_value: '0x0_u32' }
        #[inline]
        pub fn matched_orders(&self) -> Option<u32> {
            let value = self.get_buf().get_u32_at(self.offset + 37);
            if value == 0x0_u32 { None } else { Some(value) }
        }

        /// primitive field - 'OPTIONAL' { null_value: '0x0_u32' }
        #[inline]
        pub fn submitted_cancels(&self) -> Option<u32> {
            let value = self.get_buf().get_u32_at(self.offset + 41);
            if value == 0x0_u32 { None } else { Some(value) }
        }

        /// primitive field - 'OPTIONAL' { null_value: '0x0_u32' }
        #[inline]
        pub fn failed_cancels(&self) -> Option<u32> {
            let value = self.get_buf().get_u32_at(self.offset + 45);
            if value == 0x0_u32 { None } else { Some(value) }
        }

        /// primitive field - 'OPTIONAL' { null_value: '-9223372036854775808_i64' }
        #[inline]
        pub fn resolved_base_qty_scaled(&self) -> Option<i64> {
            if self.acting_version() < 2 {
                return None;
            }

            let value = self.get_buf().get_i64_at(self.offset + 49);
            if value == -9223372036854775808_i64 {
                None
            } else {
                Some(value)
            }
        }

        /// primitive field - 'OPTIONAL' { null_value: '-9223372036854775808_i64' }
        #[inline]
        pub fn submitted_quote_qty_scaled(&self) -> Option<i64> {
            if self.acting_version() < 2 {
                return None;
            }

            let value = self.get_buf().get_i64_at(self.offset + 57);
            if value == -9223372036854775808_i64 {
                None
            } else {
                Some(value)
            }
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn cancelled_orders_truncated(&self) -> u8 {
            if self.acting_version() < 27 {
                return 0xff_u8;
            }

            self.get_buf().get_u8_at(self.offset + 65)
        }

        /// REQUIRED enum
        #[inline]
        pub fn listing_status(&self) -> cancel_all_listing_status::CancelAllListingStatus {
            if self.acting_version() < 29 {
                return cancel_all_listing_status::CancelAllListingStatus::default();
            }

            self.get_buf().get_u8_at(self.offset + 66).into()
        }

        /// primitive field - 'OPTIONAL' { null_value: '0x0_u32' }
        #[inline]
        pub fn matched_triggers(&self) -> Option<u32> {
            if self.acting_version() < 50 {
                return None;
            }

            let value = self.get_buf().get_u32_at(self.offset + 67);
            if value == 0x0_u32 { None } else { Some(value) }
        }

        /// REQUIRED enum
        #[inline]
        pub fn modify_action(&self) -> replace_action::ReplaceAction {
            if self.acting_version() < 53 {
                return replace_action::ReplaceAction::default();
            }

            self.get_buf().get_u8_at(self.offset + 71).into()
        }

        /// primitive field - 'OPTIONAL' { null_value: '0x0_u64' }
        #[inline]
        pub fn old_order_id(&self) -> Option<u64> {
            if self.acting_version() < 53 {
                return None;
            }

            let value = self.get_buf().get_u64_at(self.offset + 72);
            if value == 0x0_u64 { None } else { Some(value) }
        }

        /// primitive field - 'OPTIONAL' { null_value: '0x0_u64' }
        #[inline]
        pub fn take_profit_trigger_id(&self) -> Option<u64> {
            if self.acting_version() < 53 {
                return None;
            }

            let value = self.get_buf().get_u64_at(self.offset + 80);
            if value == 0x0_u64 { None } else { Some(value) }
        }

        /// primitive field - 'OPTIONAL' { null_value: '0x0_u64' }
        #[inline]
        pub fn stop_loss_trigger_id(&self) -> Option<u64> {
            if self.acting_version() < 53 {
                return None;
            }

            let value = self.get_buf().get_u64_at(self.offset + 88);
            if value == 0x0_u64 { None } else { Some(value) }
        }

        /// primitive field - 'OPTIONAL' { null_value: '0x0_u64' }
        #[inline]
        pub fn trailing_stop_trigger_id(&self) -> Option<u64> {
            if self.acting_version() < 53 {
                return None;
            }

            let value = self.get_buf().get_u64_at(self.offset + 96);
            if value == 0x0_u64 { None } else { Some(value) }
        }

        /// GROUP DECODER (id=13, description='For non-dry-run CANCEL_ALL_ORDERS, the orders whose cancellation was requested, at most 200, oldest first (the order in which they were created); when more were cancelled, the 200 oldest. Each order reports its final state in order events; empty for other commands and for a dry run, whatever listingStatus says. Resending the same correlationId and criteria within 120 seconds returns the original counts and timestamp without a listing, with listingStatus NOT_RETAINED_READ_OPEN_ORDERS, and requests no new cancellations. An initial non-dry-run response that left one of the 200 oldest matched orders uncancelled and requested the cancellation of an order past them is listed the same way, empty; one whose requested cancellations are all among the 200 oldest lists every one')
        #[inline]
        pub fn cancelled_orders_decoder(self) -> Option<CancelledOrdersDecoder<Self>> {
            if self.acting_version() < 27 {
                return None;
            }

            Some(CancelledOrdersDecoder::default().wrap(self))
        }
    }

    #[derive(Debug, Default)]
    pub struct CancelledOrdersDecoder<P> {
        parent: Option<P>,
        block_length: u16,
        count: u16,
        index: usize,
        offset: usize,
    }

    impl<'a, P> ActingVersion for CancelledOrdersDecoder<P>
    where
        P: Reader<'a> + ActingVersion + Default,
    {
        #[inline]
        fn acting_version(&self) -> u16 {
            self.parent.as_ref().unwrap().acting_version()
        }
    }

    impl<'a, P> Reader<'a> for CancelledOrdersDecoder<P>
    where
        P: Reader<'a> + ActingVersion + Default,
    {
        #[inline]
        fn get_buf(&self) -> &ReadBuf<'a> {
            self.parent.as_ref().expect("parent missing").get_buf()
        }
    }

    impl<'a, P> Decoder<'a> for CancelledOrdersDecoder<P>
    where
        P: Decoder<'a> + ActingVersion + Default,
    {
        #[inline]
        fn get_limit(&self) -> usize {
            self.parent.as_ref().expect("parent missing").get_limit()
        }

        #[inline]
        fn set_limit(&mut self, limit: usize) {
            self.parent
                .as_mut()
                .expect("parent missing")
                .set_limit(limit);
        }
    }

    impl<'a, P> CancelledOrdersDecoder<P>
    where
        P: Decoder<'a> + ActingVersion + Default,
    {
        pub fn wrap(mut self, mut parent: P) -> Self {
            let initial_offset = parent.get_limit();
            let block_length = parent.get_buf().get_u16_at(initial_offset);
            let count = parent.get_buf().get_u16_at(initial_offset + 2);
            parent.set_limit(initial_offset + 4);
            self.parent = Some(parent);
            self.block_length = block_length;
            self.count = count;
            self.index = usize::MAX;
            self.offset = 0;
            self
        }

        /// group token - Token{signal=BEGIN_GROUP, name='cancelledOrders', referencedName='null', description='For non-dry-run CANCEL_ALL_ORDERS, the orders whose cancellation was requested, at most 200, oldest first (the order in which they were created); when more were cancelled, the 200 oldest. Each order reports its final state in order events; empty for other commands and for a dry run, whatever listingStatus says. Resending the same correlationId and criteria within 120 seconds returns the original counts and timestamp without a listing, with listingStatus NOT_RETAINED_READ_OPEN_ORDERS, and requests no new cancellations. An initial non-dry-run response that left one of the 200 oldest matched orders uncancelled and requested the cancellation of an order past them is listed the same way, empty; one whose requested cancellations are all among the 200 oldest lists every one', packageName='null', id=13, version=27, deprecated=0, encodedLength=8, offset=104, componentTokenCount=15, encoding=Encoding{presence=REQUIRED, primitiveType=null, byteOrder=LITTLE_ENDIAN, minValue=null, maxValue=null, nullValue=null, constValue=null, characterEncoding='null', epoch='null', timeUnit=null, semanticType='null'}}
        #[inline]
        pub fn parent(&mut self) -> SbeResult<P> {
            self.parent.take().ok_or(SbeErr::ParentNotSet)
        }

        #[inline]
        pub fn acting_version(&mut self) -> u16 {
            self.parent.as_ref().unwrap().acting_version()
        }

        #[inline]
        pub fn count(&self) -> u16 {
            self.count
        }

        /// will return Some(current index) when successful otherwise None
        pub fn advance(&mut self) -> SbeResult<Option<usize>> {
            let index = self.index.wrapping_add(1);
            if index >= self.count as usize {
                return Ok(None);
            }
            if let Some(parent) = self.parent.as_mut() {
                self.offset = parent.get_limit();
                parent.set_limit(self.offset + self.block_length as usize);
                self.index = index;
                Ok(Some(index))
            } else {
                Err(SbeErr::ParentNotSet)
            }
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn order_id(&self) -> u64 {
            self.get_buf().get_u64_at(self.offset)
        }

        /// VAR_DATA DECODER - character encoding: 'US-ASCII'
        #[inline]
        pub fn client_order_id_decoder(&mut self) -> (usize, usize) {
            let offset = self.parent.as_ref().expect("parent missing").get_limit();
            let data_length = self.get_buf().get_u32_at(offset) as usize;
            self.parent
                .as_mut()
                .unwrap()
                .set_limit(offset + 4 + data_length);
            (offset + 4, data_length)
        }

        #[inline]
        pub fn client_order_id_slice(&'a self, coordinates: (usize, usize)) -> &'a [u8] {
            debug_assert!(self.get_limit() >= coordinates.0 + coordinates.1);
            self.get_buf().get_slice_at(coordinates.0, coordinates.1)
        }
    }
} // end decoder
