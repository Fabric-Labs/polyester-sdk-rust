#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum TriggerType {
    STOP_LOSS = 0x1_u8,
    TAKE_PROFIT = 0x2_u8,
    TRAILING_STOP = 0x3_u8,
    TWAP = 0x4_u8,
    LADDER = 0x5_u8,
    POV = 0x6_u8,
    #[default]
    NullVal = 0xff_u8,
}
impl From<u8> for TriggerType {
    #[inline]
    fn from(v: u8) -> Self {
        match v {
            0x1_u8 => Self::STOP_LOSS,
            0x2_u8 => Self::TAKE_PROFIT,
            0x3_u8 => Self::TRAILING_STOP,
            0x4_u8 => Self::TWAP,
            0x5_u8 => Self::LADDER,
            0x6_u8 => Self::POV,
            _ => Self::NullVal,
        }
    }
}
impl From<TriggerType> for u8 {
    #[inline]
    fn from(v: TriggerType) -> Self {
        match v {
            TriggerType::STOP_LOSS => 0x1_u8,
            TriggerType::TAKE_PROFIT => 0x2_u8,
            TriggerType::TRAILING_STOP => 0x3_u8,
            TriggerType::TWAP => 0x4_u8,
            TriggerType::LADDER => 0x5_u8,
            TriggerType::POV => 0x6_u8,
            TriggerType::NullVal => 0xff_u8,
        }
    }
}
impl core::str::FromStr for TriggerType {
    type Err = ();

    #[inline]
    fn from_str(v: &str) -> core::result::Result<Self, Self::Err> {
        match v {
            "STOP_LOSS" => Ok(Self::STOP_LOSS),
            "TAKE_PROFIT" => Ok(Self::TAKE_PROFIT),
            "TRAILING_STOP" => Ok(Self::TRAILING_STOP),
            "TWAP" => Ok(Self::TWAP),
            "LADDER" => Ok(Self::LADDER),
            "POV" => Ok(Self::POV),
            _ => Ok(Self::NullVal),
        }
    }
}
impl core::fmt::Display for TriggerType {
    #[inline]
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::STOP_LOSS => write!(f, "STOP_LOSS"),
            Self::TAKE_PROFIT => write!(f, "TAKE_PROFIT"),
            Self::TRAILING_STOP => write!(f, "TRAILING_STOP"),
            Self::TWAP => write!(f, "TWAP"),
            Self::LADDER => write!(f, "LADDER"),
            Self::POV => write!(f, "POV"),
            Self::NullVal => write!(f, "NullVal"),
        }
    }
}
