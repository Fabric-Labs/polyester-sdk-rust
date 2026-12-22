use super::*;

pub use decoder::ModifyTriggerDecoder;
pub use encoder::ModifyTriggerEncoder;

pub use super::SBE_SCHEMA_ID;
pub use super::SBE_SCHEMA_VERSION;
pub use super::SBE_SEMANTIC_VERSION;

pub const SBE_BLOCK_LENGTH: u16 = 89;
pub const SBE_TEMPLATE_ID: u16 = 39;

pub mod encoder {
    use super::*;
    use message_header_codec::*;

    #[derive(Debug, Default)]
    pub struct ModifyTriggerEncoder<'a> {
        buf: WriteBuf<'a>,
        initial_offset: usize,
        offset: usize,
        limit: usize,
    }

    impl<'a> Writer<'a> for ModifyTriggerEncoder<'a> {
        #[inline]
        fn get_buf_mut(&mut self) -> &mut WriteBuf<'a> {
            &mut self.buf
        }
    }

    impl<'a> Encoder<'a> for ModifyTriggerEncoder<'a> {
        #[inline]
        fn get_limit(&self) -> usize {
            self.limit
        }

        #[inline]
        fn set_limit(&mut self, limit: usize) {
            self.limit = limit;
        }
    }

    impl<'a> ModifyTriggerEncoder<'a> {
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

        /// primitive field 'timestampMs'
        /// - min value: 1
        /// - max value: -2
        /// - null value: 0x0_u64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 16
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn timestamp_ms(&mut self, value: u64) {
            let offset = self.offset + 16;
            self.get_buf_mut().put_u64_at(offset, value);
        }

        /// primitive field 'recvWindowMs'
        /// - min value: 1
        /// - max value: 4294967294
        /// - null value: 0x0_u32
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 24
        /// - encodedLength: 4
        /// - version: 0
        #[inline]
        pub fn recv_window_ms(&mut self, value: u32) {
            let offset = self.offset + 24;
            self.get_buf_mut().put_u32_at(offset, value);
        }

        /// primitive field 'triggerId'
        /// - min value: 0
        /// - max value: -2
        /// - null value: 0xffffffffffffffff_u64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 28
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn trigger_id(&mut self, value: u64) {
            let offset = self.offset + 28;
            self.get_buf_mut().put_u64_at(offset, value);
        }

        /// primitive field 'symbolId'
        /// - min value: 1
        /// - max value: 4294967294
        /// - null value: 0x0_u32
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 36
        /// - encodedLength: 4
        /// - version: 0
        #[inline]
        pub fn symbol_id(&mut self, value: u32) {
            let offset = self.offset + 36;
            self.get_buf_mut().put_u32_at(offset, value);
        }

        /// primitive field 'patchMask'
        /// - min value: 0
        /// - max value: 254
        /// - null value: 0xff_u8
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 40
        /// - encodedLength: 1
        /// - version: 0
        #[inline]
        pub fn patch_mask(&mut self, value: u8) {
            let offset = self.offset + 40;
            self.get_buf_mut().put_u8_at(offset, value);
        }

        /// primitive field 'triggerPriceTicks'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 41
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn trigger_price_ticks(&mut self, value: i64) {
            let offset = self.offset + 41;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        /// primitive field 'limitPriceTicks'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 49
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn limit_price_ticks(&mut self, value: i64) {
            let offset = self.offset + 49;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        /// primitive field 'activationPriceTicks'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 57
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn activation_price_ticks(&mut self, value: i64) {
            let offset = self.offset + 57;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        /// primitive field 'trailingDistanceTicks'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 65
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn trailing_distance_ticks(&mut self, value: i64) {
            let offset = self.offset + 65;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        /// primitive field 'trailingDistanceBps'
        /// - min value: -2147483647
        /// - max value: 2147483647
        /// - null value: -2147483648_i32
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 73
        /// - encodedLength: 4
        /// - version: 0
        #[inline]
        pub fn trailing_distance_bps(&mut self, value: i32) {
            let offset = self.offset + 73;
            self.get_buf_mut().put_i32_at(offset, value);
        }

        /// primitive field 'maxSlippageTicks'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 77
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn max_slippage_ticks(&mut self, value: i64) {
            let offset = self.offset + 77;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        /// primitive field 'maxSlippageBps'
        /// - min value: -2147483647
        /// - max value: 2147483647
        /// - null value: -2147483648_i32
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 85
        /// - encodedLength: 4
        /// - version: 0
        #[inline]
        pub fn max_slippage_bps(&mut self, value: i32) {
            let offset = self.offset + 85;
            self.get_buf_mut().put_i32_at(offset, value);
        }
    }
} // end encoder

pub mod decoder {
    use super::*;
    use message_header_codec::*;

    #[derive(Clone, Copy, Debug, Default)]
    pub struct ModifyTriggerDecoder<'a> {
        buf: ReadBuf<'a>,
        initial_offset: usize,
        offset: usize,
        limit: usize,
        pub acting_block_length: u16,
        pub acting_version: u16,
    }

    impl ActingVersion for ModifyTriggerDecoder<'_> {
        #[inline]
        fn acting_version(&self) -> u16 {
            self.acting_version
        }
    }

    impl<'a> Reader<'a> for ModifyTriggerDecoder<'a> {
        #[inline]
        fn get_buf(&self) -> &ReadBuf<'a> {
            &self.buf
        }
    }

    impl<'a> Decoder<'a> for ModifyTriggerDecoder<'a> {
        #[inline]
        fn get_limit(&self) -> usize {
            self.limit
        }

        #[inline]
        fn set_limit(&mut self, limit: usize) {
            self.limit = limit;
        }
    }

    impl<'a> ModifyTriggerDecoder<'a> {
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

        /// primitive field - 'OPTIONAL' { null_value: '0x0_u64' }
        #[inline]
        pub fn timestamp_ms(&self) -> Option<u64> {
            let value = self.get_buf().get_u64_at(self.offset + 16);
            if value == 0x0_u64 { None } else { Some(value) }
        }

        /// primitive field - 'OPTIONAL' { null_value: '0x0_u32' }
        #[inline]
        pub fn recv_window_ms(&self) -> Option<u32> {
            let value = self.get_buf().get_u32_at(self.offset + 24);
            if value == 0x0_u32 { None } else { Some(value) }
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn trigger_id(&self) -> u64 {
            self.get_buf().get_u64_at(self.offset + 28)
        }

        /// primitive field - 'OPTIONAL' { null_value: '0x0_u32' }
        #[inline]
        pub fn symbol_id(&self) -> Option<u32> {
            let value = self.get_buf().get_u32_at(self.offset + 36);
            if value == 0x0_u32 { None } else { Some(value) }
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn patch_mask(&self) -> u8 {
            self.get_buf().get_u8_at(self.offset + 40)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn trigger_price_ticks(&self) -> i64 {
            self.get_buf().get_i64_at(self.offset + 41)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn limit_price_ticks(&self) -> i64 {
            self.get_buf().get_i64_at(self.offset + 49)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn activation_price_ticks(&self) -> i64 {
            self.get_buf().get_i64_at(self.offset + 57)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn trailing_distance_ticks(&self) -> i64 {
            self.get_buf().get_i64_at(self.offset + 65)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn trailing_distance_bps(&self) -> i32 {
            self.get_buf().get_i32_at(self.offset + 73)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn max_slippage_ticks(&self) -> i64 {
            self.get_buf().get_i64_at(self.offset + 77)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn max_slippage_bps(&self) -> i32 {
            self.get_buf().get_i32_at(self.offset + 85)
        }
    }
} // end decoder
