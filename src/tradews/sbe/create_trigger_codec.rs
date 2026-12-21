use super::*;

pub use decoder::CreateTriggerDecoder;
pub use encoder::CreateTriggerEncoder;

pub use super::SBE_SCHEMA_ID;
pub use super::SBE_SCHEMA_VERSION;
pub use super::SBE_SEMANTIC_VERSION;

pub const SBE_BLOCK_LENGTH: u16 = 145;
pub const SBE_TEMPLATE_ID: u16 = 34;

pub mod encoder {
    use super::*;
    use message_header_codec::*;

    #[derive(Debug, Default)]
    pub struct CreateTriggerEncoder<'a> {
        buf: WriteBuf<'a>,
        initial_offset: usize,
        offset: usize,
        limit: usize,
    }

    impl<'a> Writer<'a> for CreateTriggerEncoder<'a> {
        #[inline]
        fn get_buf_mut(&mut self) -> &mut WriteBuf<'a> {
            &mut self.buf
        }
    }

    impl<'a> Encoder<'a> for CreateTriggerEncoder<'a> {
        #[inline]
        fn get_limit(&self) -> usize {
            self.limit
        }

        #[inline]
        fn set_limit(&mut self, limit: usize) {
            self.limit = limit;
        }
    }

    impl<'a> CreateTriggerEncoder<'a> {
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

        /// primitive field 'symbolId'
        /// - min value: 0
        /// - max value: 4294967294
        /// - null value: 0xffffffff_u32
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 28
        /// - encodedLength: 4
        /// - version: 0
        #[inline]
        pub fn symbol_id(&mut self, value: u32) {
            let offset = self.offset + 28;
            self.get_buf_mut().put_u32_at(offset, value);
        }

        /// primitive field 'qtyScaled'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 32
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn qty_scaled(&mut self, value: i64) {
            let offset = self.offset + 32;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        /// REQUIRED enum
        #[inline]
        pub fn fee_asset(&mut self, value: fee_asset::FeeAsset) {
            let offset = self.offset + 40;
            self.get_buf_mut().put_u8_at(offset, value as u8)
        }

        /// REQUIRED enum
        #[inline]
        pub fn stp_mode(&mut self, value: stp_mode::STPMode) {
            let offset = self.offset + 41;
            self.get_buf_mut().put_u8_at(offset, value as u8)
        }

        /// REQUIRED enum
        #[inline]
        pub fn trigger_type(&mut self, value: trigger_type::TriggerType) {
            let offset = self.offset + 42;
            self.get_buf_mut().put_u8_at(offset, value as u8)
        }

        /// REQUIRED enum
        #[inline]
        pub fn side(&mut self, value: side::Side) {
            let offset = self.offset + 43;
            self.get_buf_mut().put_u8_at(offset, value as u8)
        }

        /// REQUIRED enum
        #[inline]
        pub fn execution(&mut self, value: trigger_execution::TriggerExecution) {
            let offset = self.offset + 44;
            self.get_buf_mut().put_u8_at(offset, value as u8)
        }

        /// REQUIRED enum
        #[inline]
        pub fn trigger_price_source(&mut self, value: trigger_price_source::TriggerPriceSource) {
            let offset = self.offset + 45;
            self.get_buf_mut().put_u8_at(offset, value as u8)
        }

        /// primitive field 'postOnly'
        /// - min value: 0
        /// - max value: 254
        /// - null value: 0xff_u8
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 46
        /// - encodedLength: 1
        /// - version: 0
        #[inline]
        pub fn post_only(&mut self, value: u8) {
            let offset = self.offset + 46;
            self.get_buf_mut().put_u8_at(offset, value);
        }

        /// primitive field 'triggerPriceTicks'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 47
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn trigger_price_ticks(&mut self, value: i64) {
            let offset = self.offset + 47;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        /// primitive field 'limitPriceTicks'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 55
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn limit_price_ticks(&mut self, value: i64) {
            let offset = self.offset + 55;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        /// primitive field 'activationPriceTicks'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 63
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn activation_price_ticks(&mut self, value: i64) {
            let offset = self.offset + 63;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        /// primitive field 'trailingDistanceTicks'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 71
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn trailing_distance_ticks(&mut self, value: i64) {
            let offset = self.offset + 71;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        /// primitive field 'trailingDistanceBps'
        /// - min value: -2147483647
        /// - max value: 2147483647
        /// - null value: -2147483648_i32
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 79
        /// - encodedLength: 4
        /// - version: 0
        #[inline]
        pub fn trailing_distance_bps(&mut self, value: i32) {
            let offset = self.offset + 79;
            self.get_buf_mut().put_i32_at(offset, value);
        }

        /// primitive field 'maxSlippageTicks'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 83
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn max_slippage_ticks(&mut self, value: i64) {
            let offset = self.offset + 83;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        /// primitive field 'maxSlippageBps'
        /// - min value: -2147483647
        /// - max value: 2147483647
        /// - null value: -2147483648_i32
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 91
        /// - encodedLength: 4
        /// - version: 0
        #[inline]
        pub fn max_slippage_bps(&mut self, value: i32) {
            let offset = self.offset + 91;
            self.get_buf_mut().put_i32_at(offset, value);
        }

        /// primitive field 'durationMs'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 95
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn duration_ms(&mut self, value: i64) {
            let offset = self.offset + 95;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        /// primitive field 'sliceIntervalMs'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 103
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn slice_interval_ms(&mut self, value: i64) {
            let offset = self.offset + 103;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        /// primitive field 'priceMinTicks'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 111
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn price_min_ticks(&mut self, value: i64) {
            let offset = self.offset + 111;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        /// primitive field 'priceMaxTicks'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 119
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn price_max_ticks(&mut self, value: i64) {
            let offset = self.offset + 119;
            self.get_buf_mut().put_i64_at(offset, value);
        }

        /// primitive field 'levels'
        /// - min value: -2147483647
        /// - max value: 2147483647
        /// - null value: -2147483648_i32
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 127
        /// - encodedLength: 4
        /// - version: 0
        #[inline]
        pub fn levels(&mut self, value: i32) {
            let offset = self.offset + 127;
            self.get_buf_mut().put_i32_at(offset, value);
        }

        /// primitive field 'participationRateBps'
        /// - min value: -2147483647
        /// - max value: 2147483647
        /// - null value: -2147483648_i32
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 131
        /// - encodedLength: 4
        /// - version: 0
        #[inline]
        pub fn participation_rate_bps(&mut self, value: i32) {
            let offset = self.offset + 131;
            self.get_buf_mut().put_i32_at(offset, value);
        }

        /// REQUIRED enum
        #[inline]
        pub fn size_distribution(&mut self, value: ladder_distribution::LadderDistribution) {
            let offset = self.offset + 135;
            self.get_buf_mut().put_u8_at(offset, value as u8)
        }

        /// primitive field 'ratioBps'
        /// - min value: 1
        /// - max value: 4294967294
        /// - null value: 0x0_u32
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 136
        /// - encodedLength: 4
        /// - version: 0
        #[inline]
        pub fn ratio_bps(&mut self, value: u32) {
            let offset = self.offset + 136;
            self.get_buf_mut().put_u32_at(offset, value);
        }

        /// primitive field 'jitterEnabled'
        /// - min value: 0
        /// - max value: 254
        /// - null value: 0xff_u8
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 140
        /// - encodedLength: 1
        /// - version: 0
        #[inline]
        pub fn jitter_enabled(&mut self, value: u8) {
            let offset = self.offset + 140;
            self.get_buf_mut().put_u8_at(offset, value);
        }

        /// primitive field 'sliceSizeVarianceBps'
        /// - min value: -2147483647
        /// - max value: 2147483647
        /// - null value: -2147483648_i32
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 141
        /// - encodedLength: 4
        /// - version: 0
        #[inline]
        pub fn slice_size_variance_bps(&mut self, value: i32) {
            let offset = self.offset + 141;
            self.get_buf_mut().put_i32_at(offset, value);
        }

        /// GROUP ENCODER (id=31, description='A ladder's own prices instead of a range: 2 to 100 strictly increasing, tick-aligned prices, one order each. Empty for a ladder priced by range and for other strategies')
        #[inline]
        pub fn custom_prices_encoder(
            self,
            count: u16,
            custom_prices_encoder: CustomPricesEncoder<Self>,
        ) -> CustomPricesEncoder<Self> {
            custom_prices_encoder.wrap(self, count)
        }

        /// GROUP ENCODER (id=33, description='Required only for a CUSTOM ladder: one weight per level in ascending price order, totaling 10000 basis points. Empty otherwise')
        #[inline]
        pub fn weights_bps_encoder(
            self,
            count: u16,
            weights_bps_encoder: WeightsBpsEncoder<Self>,
        ) -> WeightsBpsEncoder<Self> {
            weights_bps_encoder.wrap(self, count)
        }

        /// VAR_DATA ENCODER - character encoding: 'US-ASCII'
        #[inline]
        pub fn client_trigger_id(&mut self, value: &[u8]) {
            let limit = self.get_limit();
            let data_length = value.len();
            self.set_limit(limit + 4 + data_length);
            self.get_buf_mut().put_u32_at(limit, data_length as u32);
            self.get_buf_mut().put_slice_at(limit + 4, value);
        }
    }

    #[derive(Debug, Default)]
    pub struct CustomPricesEncoder<P> {
        parent: Option<P>,
        count: u16,
        index: usize,
        offset: usize,
        initial_limit: usize,
    }

    impl<'a, P> Writer<'a> for CustomPricesEncoder<P>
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

    impl<'a, P> Encoder<'a> for CustomPricesEncoder<P>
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

    impl<'a, P> CustomPricesEncoder<P>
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

        /// primitive field 'priceTicks'
        /// - min value: -9223372036854775807
        /// - max value: 9223372036854775807
        /// - null value: -9223372036854775808_i64
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 0
        /// - encodedLength: 8
        /// - version: 0
        #[inline]
        pub fn price_ticks(&mut self, value: i64) {
            let offset = self.offset;
            self.get_buf_mut().put_i64_at(offset, value);
        }
    }

    #[derive(Debug, Default)]
    pub struct WeightsBpsEncoder<P> {
        parent: Option<P>,
        count: u16,
        index: usize,
        offset: usize,
        initial_limit: usize,
    }

    impl<'a, P> Writer<'a> for WeightsBpsEncoder<P>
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

    impl<'a, P> Encoder<'a> for WeightsBpsEncoder<P>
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

    impl<'a, P> WeightsBpsEncoder<P>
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
            4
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

        /// primitive field 'weightBps'
        /// - min value: 0
        /// - max value: 4294967294
        /// - null value: 0xffffffff_u32
        /// - characterEncoding: null
        /// - semanticType: null
        /// - encodedOffset: 0
        /// - encodedLength: 4
        /// - version: 0
        #[inline]
        pub fn weight_bps(&mut self, value: u32) {
            let offset = self.offset;
            self.get_buf_mut().put_u32_at(offset, value);
        }
    }
} // end encoder

pub mod decoder {
    use super::*;
    use message_header_codec::*;

    #[derive(Clone, Copy, Debug, Default)]
    pub struct CreateTriggerDecoder<'a> {
        buf: ReadBuf<'a>,
        initial_offset: usize,
        offset: usize,
        limit: usize,
        pub acting_block_length: u16,
        pub acting_version: u16,
    }

    impl ActingVersion for CreateTriggerDecoder<'_> {
        #[inline]
        fn acting_version(&self) -> u16 {
            self.acting_version
        }
    }

    impl<'a> Reader<'a> for CreateTriggerDecoder<'a> {
        #[inline]
        fn get_buf(&self) -> &ReadBuf<'a> {
            &self.buf
        }
    }

    impl<'a> Decoder<'a> for CreateTriggerDecoder<'a> {
        #[inline]
        fn get_limit(&self) -> usize {
            self.limit
        }

        #[inline]
        fn set_limit(&mut self, limit: usize) {
            self.limit = limit;
        }
    }

    impl<'a> CreateTriggerDecoder<'a> {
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
        pub fn symbol_id(&self) -> u32 {
            self.get_buf().get_u32_at(self.offset + 28)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn qty_scaled(&self) -> i64 {
            self.get_buf().get_i64_at(self.offset + 32)
        }

        /// REQUIRED enum
        #[inline]
        pub fn fee_asset(&self) -> fee_asset::FeeAsset {
            self.get_buf().get_u8_at(self.offset + 40).into()
        }

        /// REQUIRED enum
        #[inline]
        pub fn stp_mode(&self) -> stp_mode::STPMode {
            self.get_buf().get_u8_at(self.offset + 41).into()
        }

        /// REQUIRED enum
        #[inline]
        pub fn trigger_type(&self) -> trigger_type::TriggerType {
            self.get_buf().get_u8_at(self.offset + 42).into()
        }

        /// REQUIRED enum
        #[inline]
        pub fn side(&self) -> side::Side {
            self.get_buf().get_u8_at(self.offset + 43).into()
        }

        /// REQUIRED enum
        #[inline]
        pub fn execution(&self) -> trigger_execution::TriggerExecution {
            self.get_buf().get_u8_at(self.offset + 44).into()
        }

        /// REQUIRED enum
        #[inline]
        pub fn trigger_price_source(&self) -> trigger_price_source::TriggerPriceSource {
            self.get_buf().get_u8_at(self.offset + 45).into()
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn post_only(&self) -> u8 {
            self.get_buf().get_u8_at(self.offset + 46)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn trigger_price_ticks(&self) -> i64 {
            self.get_buf().get_i64_at(self.offset + 47)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn limit_price_ticks(&self) -> i64 {
            self.get_buf().get_i64_at(self.offset + 55)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn activation_price_ticks(&self) -> i64 {
            self.get_buf().get_i64_at(self.offset + 63)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn trailing_distance_ticks(&self) -> i64 {
            self.get_buf().get_i64_at(self.offset + 71)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn trailing_distance_bps(&self) -> i32 {
            self.get_buf().get_i32_at(self.offset + 79)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn max_slippage_ticks(&self) -> i64 {
            self.get_buf().get_i64_at(self.offset + 83)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn max_slippage_bps(&self) -> i32 {
            self.get_buf().get_i32_at(self.offset + 91)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn duration_ms(&self) -> i64 {
            self.get_buf().get_i64_at(self.offset + 95)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn slice_interval_ms(&self) -> i64 {
            self.get_buf().get_i64_at(self.offset + 103)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn price_min_ticks(&self) -> i64 {
            self.get_buf().get_i64_at(self.offset + 111)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn price_max_ticks(&self) -> i64 {
            self.get_buf().get_i64_at(self.offset + 119)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn levels(&self) -> i32 {
            self.get_buf().get_i32_at(self.offset + 127)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn participation_rate_bps(&self) -> i32 {
            self.get_buf().get_i32_at(self.offset + 131)
        }

        /// REQUIRED enum
        #[inline]
        pub fn size_distribution(&self) -> ladder_distribution::LadderDistribution {
            self.get_buf().get_u8_at(self.offset + 135).into()
        }

        /// primitive field - 'OPTIONAL' { null_value: '0x0_u32' }
        #[inline]
        pub fn ratio_bps(&self) -> Option<u32> {
            let value = self.get_buf().get_u32_at(self.offset + 136);
            if value == 0x0_u32 { None } else { Some(value) }
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn jitter_enabled(&self) -> u8 {
            self.get_buf().get_u8_at(self.offset + 140)
        }

        /// primitive field - 'REQUIRED'
        #[inline]
        pub fn slice_size_variance_bps(&self) -> i32 {
            self.get_buf().get_i32_at(self.offset + 141)
        }

        /// GROUP DECODER (id=31, description='A ladder's own prices instead of a range: 2 to 100 strictly increasing, tick-aligned prices, one order each. Empty for a ladder priced by range and for other strategies')
        #[inline]
        pub fn custom_prices_decoder(self) -> CustomPricesDecoder<Self> {
            CustomPricesDecoder::default().wrap(self)
        }

        /// GROUP DECODER (id=33, description='Required only for a CUSTOM ladder: one weight per level in ascending price order, totaling 10000 basis points. Empty otherwise')
        #[inline]
        pub fn weights_bps_decoder(self) -> WeightsBpsDecoder<Self> {
            WeightsBpsDecoder::default().wrap(self)
        }

        /// VAR_DATA DECODER - character encoding: 'US-ASCII'
        #[inline]
        pub fn client_trigger_id_decoder(&mut self) -> (usize, usize) {
            let offset = self.get_limit();
            let data_length = self.get_buf().get_u32_at(offset) as usize;
            self.set_limit(offset + 4 + data_length);
            (offset + 4, data_length)
        }

        #[inline]
        pub fn client_trigger_id_slice(&'a self, coordinates: (usize, usize)) -> &'a [u8] {
            debug_assert!(self.get_limit() >= coordinates.0 + coordinates.1);
            self.get_buf().get_slice_at(coordinates.0, coordinates.1)
        }
    }

    #[derive(Debug, Default)]
    pub struct CustomPricesDecoder<P> {
        parent: Option<P>,
        block_length: u16,
        count: u16,
        index: usize,
        offset: usize,
    }

    impl<'a, P> ActingVersion for CustomPricesDecoder<P>
    where
        P: Reader<'a> + ActingVersion + Default,
    {
        #[inline]
        fn acting_version(&self) -> u16 {
            self.parent.as_ref().unwrap().acting_version()
        }
    }

    impl<'a, P> Reader<'a> for CustomPricesDecoder<P>
    where
        P: Reader<'a> + Default,
    {
        #[inline]
        fn get_buf(&self) -> &ReadBuf<'a> {
            self.parent.as_ref().expect("parent missing").get_buf()
        }
    }

    impl<'a, P> Decoder<'a> for CustomPricesDecoder<P>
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

    impl<'a, P> CustomPricesDecoder<P>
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

        /// group token - Token{signal=BEGIN_GROUP, name='customPrices', referencedName='null', description='A ladder's own prices instead of a range: 2 to 100 strictly increasing, tick-aligned prices, one order each. Empty for a ladder priced by range and for other strategies', packageName='null', id=31, version=0, deprecated=0, encodedLength=8, offset=145, componentTokenCount=9, encoding=Encoding{presence=REQUIRED, primitiveType=null, byteOrder=LITTLE_ENDIAN, minValue=null, maxValue=null, nullValue=null, constValue=null, characterEncoding='null', epoch='null', timeUnit=null, semanticType='null'}}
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
        pub fn price_ticks(&self) -> i64 {
            self.get_buf().get_i64_at(self.offset)
        }
    }

    #[derive(Debug, Default)]
    pub struct WeightsBpsDecoder<P> {
        parent: Option<P>,
        block_length: u16,
        count: u16,
        index: usize,
        offset: usize,
    }

    impl<'a, P> ActingVersion for WeightsBpsDecoder<P>
    where
        P: Reader<'a> + ActingVersion + Default,
    {
        #[inline]
        fn acting_version(&self) -> u16 {
            self.parent.as_ref().unwrap().acting_version()
        }
    }

    impl<'a, P> Reader<'a> for WeightsBpsDecoder<P>
    where
        P: Reader<'a> + Default,
    {
        #[inline]
        fn get_buf(&self) -> &ReadBuf<'a> {
            self.parent.as_ref().expect("parent missing").get_buf()
        }
    }

    impl<'a, P> Decoder<'a> for WeightsBpsDecoder<P>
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

    impl<'a, P> WeightsBpsDecoder<P>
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

        /// group token - Token{signal=BEGIN_GROUP, name='weightsBps', referencedName='null', description='Required only for a CUSTOM ladder: one weight per level in ascending price order, totaling 10000 basis points. Empty otherwise', packageName='null', id=33, version=0, deprecated=0, encodedLength=4, offset=-1, componentTokenCount=9, encoding=Encoding{presence=REQUIRED, primitiveType=null, byteOrder=LITTLE_ENDIAN, minValue=null, maxValue=null, nullValue=null, constValue=null, characterEncoding='null', epoch='null', timeUnit=null, semanticType='null'}}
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
        pub fn weight_bps(&self) -> u32 {
            self.get_buf().get_u32_at(self.offset)
        }
    }
} // end decoder
