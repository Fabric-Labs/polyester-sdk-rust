#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum TriggerStatus {
    CREATED = 0x1_u8,
    ARMED = 0x2_u8,
    RUNNING = 0x3_u8,
    COMPLETED = 0x4_u8,
    CANCELED = 0x5_u8,
    FAILED = 0x6_u8,
    PAUSED = 0x7_u8,
    #[default]
    NullVal = 0xff_u8,
}
impl From<u8> for TriggerStatus {
    #[inline]
    fn from(v: u8) -> Self {
        match v {
            0x1_u8 => Self::CREATED,
            0x2_u8 => Self::ARMED,
            0x3_u8 => Self::RUNNING,
            0x4_u8 => Self::COMPLETED,
            0x5_u8 => Self::CANCELED,
            0x6_u8 => Self::FAILED,
            0x7_u8 => Self::PAUSED,
            _ => Self::NullVal,
        }
    }
}
impl From<TriggerStatus> for u8 {
    #[inline]
    fn from(v: TriggerStatus) -> Self {
        match v {
            TriggerStatus::CREATED => 0x1_u8,
            TriggerStatus::ARMED => 0x2_u8,
            TriggerStatus::RUNNING => 0x3_u8,
            TriggerStatus::COMPLETED => 0x4_u8,
            TriggerStatus::CANCELED => 0x5_u8,
            TriggerStatus::FAILED => 0x6_u8,
            TriggerStatus::PAUSED => 0x7_u8,
            TriggerStatus::NullVal => 0xff_u8,
        }
    }
}
impl core::str::FromStr for TriggerStatus {
    type Err = ();

    #[inline]
    fn from_str(v: &str) -> core::result::Result<Self, Self::Err> {
        match v {
            "CREATED" => Ok(Self::CREATED),
            "ARMED" => Ok(Self::ARMED),
            "RUNNING" => Ok(Self::RUNNING),
            "COMPLETED" => Ok(Self::COMPLETED),
            "CANCELED" => Ok(Self::CANCELED),
            "FAILED" => Ok(Self::FAILED),
            "PAUSED" => Ok(Self::PAUSED),
            _ => Ok(Self::NullVal),
        }
    }
}
impl core::fmt::Display for TriggerStatus {
    #[inline]
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::CREATED => write!(f, "CREATED"),
            Self::ARMED => write!(f, "ARMED"),
            Self::RUNNING => write!(f, "RUNNING"),
            Self::COMPLETED => write!(f, "COMPLETED"),
            Self::CANCELED => write!(f, "CANCELED"),
            Self::FAILED => write!(f, "FAILED"),
            Self::PAUSED => write!(f, "PAUSED"),
            Self::NullVal => write!(f, "NullVal"),
        }
    }
}
