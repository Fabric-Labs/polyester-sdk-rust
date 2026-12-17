use super::*;

pub use decoder::CreateOrderListOcoDecoder;
pub use encoder::CreateOrderListOcoEncoder;

pub use super::SBE_SCHEMA_ID;
pub use super::SBE_SCHEMA_VERSION;
pub use super::SBE_SEMANTIC_VERSION;

pub const SBE_BLOCK_LENGTH: u16 = 97;
pub const SBE_TEMPLATE_ID: u16 = 15;

pub mod encoder {
    use super::*;
    use message_header_codec::*;

    #[derive(Debug, Default)]
    pub struct CreateOrderListOcoEncoder<'a> {
        buf: WriteBuf<'a>,
        initial_offset: usize,
        offset: usize,
        limit: usize,
    }

    impl<'a> Writer<'a> for CreateOrderListOcoEncoder<'a> {
        #[inline]
        fn get_buf_mut(&mut self) -> &mut WriteBuf<'a> {
            &mut self.buf
        }
    }

    impl<'a> Encoder<'a> for CreateOrderListOcoEncoder<'a> {
        #[inline]
        fn get_limit(&self) -> usize {
            self.limit
        }

        #[inline]
        fn set_limit(&mut self, limit: usize) {
            self.limit = limit;
        }
    }

    impl<'a> CreateOrderListOcoEncoder<'a> {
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

        /// primitive field 'symbolId'
        /// - min value: 0
        /// - max value: 4294967294
        /// - null value: 0xffffffff_u32
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 16
        /// - encodedLength: 4
        /// - version: 0
        #[inline]
        pub fn symbol_id(&mut self, value: u32) {
            let offset = self.offset + 16;
            self.get_buf_mut().put_u32_at(offset, value);
        }

        /// REQUIRED enum
        #[inline]
        pub fn working_side(&mut self, value: side::Side) {
            let offset = self.offset + 20;
            self.get_buf_mut().put_u8_at(offset, value as u8)
        }

        /// primitive field 'workingQtyScaled'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 21
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn working_qty_scaled(&mut self, value: i64) {
            let offset = self.offset + 21;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        /// primitive field 'workingPriceTicks'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 29
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn working_price_ticks(&mut self, value: i64) {
            let offset = self.offset + 29;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        #[inline]
        pub fn working_flags(&mut self, value: order_flags::OrderFlags) {
            let offset = self.offset + 37;
            self.get_buf_mut().put_u32_at(offset, value.0)
        }

        /// REQUIRED enum
        #[inline]
        pub fn pending_side(&mut self, value: side::Side) {
            let offset = self.offset + 41;
            self.get_buf_mut().put_u8_at(offset, value as u8)
        }

        /// primitive field 'pendingQtyScaled'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 42
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn pending_qty_scaled(&mut self, value: i64) {
            let offset = self.offset + 42;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        /// primitive field 'tpTriggerPriceTicks'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 50
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn tp_trigger_price_ticks(&mut self, value: i64) {
            let offset = self.offset + 50;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        /// REQUIRED enum
        #[inline]
        pub fn tp_trigger_price_source(&mut self, value: trigger_price_source::TriggerPriceSource) {
            let offset = self.offset + 58;
            self.get_buf_mut().put_u8_at(offset, value as u8)
        }

        /// primitive field 'tpLimitPriceTicks'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 59
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn tp_limit_price_ticks(&mut self, value: i64) {
            let offset = self.offset + 59;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        /// primitive field 'slTriggerPriceTicks'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 67
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn sl_trigger_price_ticks(&mut self, value: i64) {
            let offset = self.offset + 67;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        /// REQUIRED enum
        #[inline]
        pub fn sl_trigger_price_source(&mut self, value: trigger_price_source::TriggerPriceSource) {
            let offset = self.offset + 75;
            self.get_buf_mut().put_u8_at(offset, value as u8)
        }

        /// primitive field 'slLimitPriceTicks'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 76
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn sl_limit_price_ticks(&mut self, value: i64) {
            let offset = self.offset + 76;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        /// REQUIRED enum
        #[inline]
        pub fn stp_mode(&mut self, value: stp_mode::STPMode) {
            let offset = self.offset + 84;
            self.get_buf_mut().put_u8_at(offset, value as u8)
        }

        /// primitive field 'timestampMs'
        /// - min value: 1
        /// - max value: -2
        /// - null value: 0x0_u64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 85
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn timestamp_ms(&mut self, value: u64) {
            let offset = self.offset + 85;
            self.get_buf_mut().put_u64_at(offset, value);
        }

        /// primitive field 'recvWindowMs'
        /// - min value: 1
        /// - max value: 4294967294
        /// - null value: 0x0_u32
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 93
        /// - encodedLength: 4
        /// - version: 0
        #[inline]
        pub fn recv_window_ms(&mut self, value: u32) {
            let offset = self.offset + 93;
            self.get_buf_mut().put_u32_at(offset, value);
        }

        /// VAR_DATA ENCODER - character encoding: 'US-ASCII'
        #[inline]
        pub fn client_list_id(&mut self, value: &[u8]) {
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
    pub struct CreateOrderListOcoDecoder<'a> {
        buf: ReadBuf<'a>,
        initial_offset: usize,
        offset: usize,
        limit: usize,
        pub acting_block_length: u16,
        pub acting_version: u16,
    }

    impl ActingVersion for CreateOrderListOcoDecoder<'_> {
        #[inline]
        fn acting_version(&self) -> u16 {
            self.acting_version
        }
    }

    impl<'a> Reader<'a> for CreateOrderListOcoDecoder<'a> {
        #[inline]
        fn get_buf(&self) -> &ReadBuf<'a> {
            &self.buf
        }
    }

    impl<'a> Decoder<'a> for CreateOrderListOcoDecoder<'a> {
        #[inline]
        fn get_limit(&self) -> usize {
            self.limit
        }

        #[inline]
        fn set_limit(&mut self, limit: usize) {
            self.limit = limit;
        }
    }

    impl<'a> CreateOrderListOcoDecoder<'a> {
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

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn symbol_id(&self) -> u32 {
            self.get_buf().get_u32_at(self.offset + 16)
        }

        /// REQUIRED enum
        #[inline]
        pub fn working_side(&self) -> side::Side {
            self.get_buf().get_u8_at(self.offset + 20).into()
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn working_qty_scaled(&self) -> i64 {
            self.get_buf().get_i64_at(self.offset + 21)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn working_price_ticks(&self) -> i64 {
            self.get_buf().get_i64_at(self.offset + 29)
        }

        /// BIT SET DECODER
        #[inline]
        pub fn working_flags(&self) -> order_flags::OrderFlags {
            order_flags::OrderFlags::new(self.get_buf().get_u32_at(self.offset + 37))
        }

        /// REQUIRED enum
        #[inline]
        pub fn pending_side(&self) -> side::Side {
            self.get_buf().get_u8_at(self.offset + 41).into()
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn pending_qty_scaled(&self) -> i64 {
            self.get_buf().get_i64_at(self.offset + 42)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn tp_trigger_price_ticks(&self) -> i64 {
            self.get_buf().get_i64_at(self.offset + 50)
        }

        /// REQUIRED enum
        #[inline]
        pub fn tp_trigger_price_source(&self) -> trigger_price_source::TriggerPriceSource {
            self.get_buf().get_u8_at(self.offset + 58).into()
        }

        /// primitive field - 'OPTIONAL' { null_value: '-9223372036854775808_i64' }
        #[inline]
        pub fn tp_limit_price_ticks(&self) -> Option<i64> {
            let value = self.get_buf().get_i64_at(self.offset + 59);
            if value == -9223372036854775808_i64 {
                None
            } else {
                Some(value)
            }
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn sl_trigger_price_ticks(&self) -> i64 {
            self.get_buf().get_i64_at(self.offset + 67)
        }

        /// REQUIRED enum
        #[inline]
        pub fn sl_trigger_price_source(&self) -> trigger_price_source::TriggerPriceSource {
            self.get_buf().get_u8_at(self.offset + 75).into()
        }

        /// primitive field - 'OPTIONAL' { null_value: '-9223372036854775808_i64' }
        #[inline]
        pub fn sl_limit_price_ticks(&self) -> Option<i64> {
            let value = self.get_buf().get_i64_at(self.offset + 76);
            if value == -9223372036854775808_i64 {
                None
            } else {
                Some(value)
            }
        }

        /// REQUIRED enum
        #[inline]
        pub fn stp_mode(&self) -> stp_mode::STPMode {
            self.get_buf().get_u8_at(self.offset + 84).into()
        }

        /// primitive field - 'OPTIONAL' { null_value: '0x0_u64' }
        #[inline]
        pub fn timestamp_ms(&self) -> Option<u64> {
            let value = self.get_buf().get_u64_at(self.offset + 85);
            if value == 0x0_u64 { None } else { Some(value) }
        }

        /// primitive field - 'OPTIONAL' { null_value: '0x0_u32' }
        #[inline]
        pub fn recv_window_ms(&self) -> Option<u32> {
            let value = self.get_buf().get_u32_at(self.offset + 93);
            if value == 0x0_u32 { None } else { Some(value) }
        }

        /// VAR_DATA DECODER - character encoding: 'US-ASCII'
        #[inline]
        pub fn client_list_id_decoder(&mut self) -> (usize, usize) {
            let offset = self.get_limit();
            let data_length = self.get_buf().get_u32_at(offset) as usize;
            self.set_limit(offset + 4 + data_length);
            (offset + 4, data_length)
        }

        #[inline]
        pub fn client_list_id_slice(&'a self, coordinates: (usize, usize)) -> &'a [u8] {
            debug_assert!(self.get_limit() >= coordinates.0 + coordinates.1);
            self.get_buf().get_slice_at(coordinates.0, coordinates.1)
        }
    }
} // end decoder
