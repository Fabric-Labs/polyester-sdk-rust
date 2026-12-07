#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum WorkingReason {
    NONE = 0x0_u8,
    STP_DECREMENT = 0x13_u8,
    #[default]
    NullVal = 0xff_u8,
}
impl From<u8> for WorkingReason {
    #[inline]
    fn from(v: u8) -> Self {
        match v {
            0x0_u8 => Self::NONE,
            0x13_u8 => Self::STP_DECREMENT,
            _ => Self::NullVal,
        }
    }
}
impl From<WorkingReason> for u8 {
    #[inline]
    fn from(v: WorkingReason) -> Self {
        match v {
            WorkingReason::NONE => 0x0_u8,
            WorkingReason::STP_DECREMENT => 0x13_u8,
            WorkingReason::NullVal => 0xff_u8,
        }
    }
}
impl core::str::FromStr for WorkingReason {
    type Err = ();

    #[inline]
    fn from_str(v: &str) -> core::result::Result<Self, Self::Err> {
        match v {
            "NONE" => Ok(Self::NONE),
            "STP_DECREMENT" => Ok(Self::STP_DECREMENT),
            _ => Ok(Self::NullVal),
        }
    }
}
impl core::fmt::Display for WorkingReason {
    #[inline]
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::NONE => write!(f, "NONE"),
            Self::STP_DECREMENT => write!(f, "STP_DECREMENT"),
            Self::NullVal => write!(f, "NullVal"),
        }
    }
}
