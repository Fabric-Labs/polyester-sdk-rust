#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum CancelAllTriggersStatus {
    SUBMITTED = 0x1_u8,
    DRY_RUN = 0x2_u8,
    #[default]
    NullVal = 0xff_u8,
}
impl From<u8> for CancelAllTriggersStatus {
    #[inline]
    fn from(v: u8) -> Self {
        match v {
            0x1_u8 => Self::SUBMITTED,
            0x2_u8 => Self::DRY_RUN,
            _ => Self::NullVal,
        }
    }
}
impl From<CancelAllTriggersStatus> for u8 {
    #[inline]
    fn from(v: CancelAllTriggersStatus) -> Self {
        match v {
            CancelAllTriggersStatus::SUBMITTED => 0x1_u8,
            CancelAllTriggersStatus::DRY_RUN => 0x2_u8,
            CancelAllTriggersStatus::NullVal => 0xff_u8,
        }
    }
}
impl core::str::FromStr for CancelAllTriggersStatus {
    type Err = ();

    #[inline]
    fn from_str(v: &str) -> core::result::Result<Self, Self::Err> {
        match v {
            "SUBMITTED" => Ok(Self::SUBMITTED),
            "DRY_RUN" => Ok(Self::DRY_RUN),
            _ => Ok(Self::NullVal),
        }
    }
}
impl core::fmt::Display for CancelAllTriggersStatus {
    #[inline]
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::SUBMITTED => write!(f, "SUBMITTED"),
            Self::DRY_RUN => write!(f, "DRY_RUN"),
            Self::NullVal => write!(f, "NullVal"),
        }
    }
}
