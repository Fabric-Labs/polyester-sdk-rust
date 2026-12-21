#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum TradeType {
    CONTINUOUS = 0x1_u8,
    AUCTION = 0x2_u8,
    #[default]
    NullVal = 0xff_u8,
}
impl From<u8> for TradeType {
    #[inline]
    fn from(v: u8) -> Self {
        match v {
            0x1_u8 => Self::CONTINUOUS,
            0x2_u8 => Self::AUCTION,
            _ => Self::NullVal,
        }
    }
}
impl From<TradeType> for u8 {
    #[inline]
    fn from(v: TradeType) -> Self {
        match v {
            TradeType::CONTINUOUS => 0x1_u8,
            TradeType::AUCTION => 0x2_u8,
            TradeType::NullVal => 0xff_u8,
        }
    }
}
impl core::str::FromStr for TradeType {
    type Err = ();

    #[inline]
    fn from_str(v: &str) -> core::result::Result<Self, Self::Err> {
        match v {
            "CONTINUOUS" => Ok(Self::CONTINUOUS),
            "AUCTION" => Ok(Self::AUCTION),
            _ => Ok(Self::NullVal),
        }
    }
}
impl core::fmt::Display for TradeType {
    #[inline]
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::CONTINUOUS => write!(f, "CONTINUOUS"),
            Self::AUCTION => write!(f, "AUCTION"),
            Self::NullVal => write!(f, "NullVal"),
        }
    }
}
