#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum AuctionPhase {
    COLLECTING = 0x1_u8,
    EXTENDED = 0x2_u8,
    CLOSED = 0x3_u8,
    #[default]
    NullVal = 0xff_u8,
}
impl From<u8> for AuctionPhase {
    #[inline]
    fn from(v: u8) -> Self {
        match v {
            0x1_u8 => Self::COLLECTING,
            0x2_u8 => Self::EXTENDED,
            0x3_u8 => Self::CLOSED,
            _ => Self::NullVal,
        }
    }
}
impl From<AuctionPhase> for u8 {
    #[inline]
    fn from(v: AuctionPhase) -> Self {
        match v {
            AuctionPhase::COLLECTING => 0x1_u8,
            AuctionPhase::EXTENDED => 0x2_u8,
            AuctionPhase::CLOSED => 0x3_u8,
            AuctionPhase::NullVal => 0xff_u8,
        }
    }
}
impl core::str::FromStr for AuctionPhase {
    type Err = ();

    #[inline]
    fn from_str(v: &str) -> core::result::Result<Self, Self::Err> {
        match v {
            "COLLECTING" => Ok(Self::COLLECTING),
            "EXTENDED" => Ok(Self::EXTENDED),
            "CLOSED" => Ok(Self::CLOSED),
            _ => Ok(Self::NullVal),
        }
    }
}
impl core::fmt::Display for AuctionPhase {
    #[inline]
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::COLLECTING => write!(f, "COLLECTING"),
            Self::EXTENDED => write!(f, "EXTENDED"),
            Self::CLOSED => write!(f, "CLOSED"),
            Self::NullVal => write!(f, "NullVal"),
        }
    }
}
