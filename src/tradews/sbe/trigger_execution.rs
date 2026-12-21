#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum TriggerExecution {
    MARKET_IOC = 0x1_u8,
    LIMIT_GTC = 0x2_u8,
    LIMIT_IOC = 0x3_u8,
    LIMIT_FOK = 0x4_u8,
    #[default]
    NullVal = 0xff_u8,
}
impl From<u8> for TriggerExecution {
    #[inline]
    fn from(v: u8) -> Self {
        match v {
            0x1_u8 => Self::MARKET_IOC,
            0x2_u8 => Self::LIMIT_GTC,
            0x3_u8 => Self::LIMIT_IOC,
            0x4_u8 => Self::LIMIT_FOK,
            _ => Self::NullVal,
        }
    }
}
impl From<TriggerExecution> for u8 {
    #[inline]
    fn from(v: TriggerExecution) -> Self {
        match v {
            TriggerExecution::MARKET_IOC => 0x1_u8,
            TriggerExecution::LIMIT_GTC => 0x2_u8,
            TriggerExecution::LIMIT_IOC => 0x3_u8,
            TriggerExecution::LIMIT_FOK => 0x4_u8,
            TriggerExecution::NullVal => 0xff_u8,
        }
    }
}
impl core::str::FromStr for TriggerExecution {
    type Err = ();

    #[inline]
    fn from_str(v: &str) -> core::result::Result<Self, Self::Err> {
        match v {
            "MARKET_IOC" => Ok(Self::MARKET_IOC),
            "LIMIT_GTC" => Ok(Self::LIMIT_GTC),
            "LIMIT_IOC" => Ok(Self::LIMIT_IOC),
            "LIMIT_FOK" => Ok(Self::LIMIT_FOK),
            _ => Ok(Self::NullVal),
        }
    }
}
impl core::fmt::Display for TriggerExecution {
    #[inline]
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::MARKET_IOC => write!(f, "MARKET_IOC"),
            Self::LIMIT_GTC => write!(f, "LIMIT_GTC"),
            Self::LIMIT_IOC => write!(f, "LIMIT_IOC"),
            Self::LIMIT_FOK => write!(f, "LIMIT_FOK"),
            Self::NullVal => write!(f, "NullVal"),
        }
    }
}
