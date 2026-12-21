#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum LadderDistribution {
    EVEN = 0x4_u8,
    LINEAR_INCREASING = 0x5_u8,
    LINEAR_DECREASING = 0x6_u8,
    EXPONENTIAL = 0x7_u8,
    CUSTOM = 0x8_u8,
    #[default]
    NullVal = 0xff_u8,
}
impl From<u8> for LadderDistribution {
    #[inline]
    fn from(v: u8) -> Self {
        match v {
            0x4_u8 => Self::EVEN,
            0x5_u8 => Self::LINEAR_INCREASING,
            0x6_u8 => Self::LINEAR_DECREASING,
            0x7_u8 => Self::EXPONENTIAL,
            0x8_u8 => Self::CUSTOM,
            _ => Self::NullVal,
        }
    }
}
impl From<LadderDistribution> for u8 {
    #[inline]
    fn from(v: LadderDistribution) -> Self {
        match v {
            LadderDistribution::EVEN => 0x4_u8,
            LadderDistribution::LINEAR_INCREASING => 0x5_u8,
            LadderDistribution::LINEAR_DECREASING => 0x6_u8,
            LadderDistribution::EXPONENTIAL => 0x7_u8,
            LadderDistribution::CUSTOM => 0x8_u8,
            LadderDistribution::NullVal => 0xff_u8,
        }
    }
}
impl core::str::FromStr for LadderDistribution {
    type Err = ();

    #[inline]
    fn from_str(v: &str) -> core::result::Result<Self, Self::Err> {
        match v {
            "EVEN" => Ok(Self::EVEN),
            "LINEAR_INCREASING" => Ok(Self::LINEAR_INCREASING),
            "LINEAR_DECREASING" => Ok(Self::LINEAR_DECREASING),
            "EXPONENTIAL" => Ok(Self::EXPONENTIAL),
            "CUSTOM" => Ok(Self::CUSTOM),
            _ => Ok(Self::NullVal),
        }
    }
}
impl core::fmt::Display for LadderDistribution {
    #[inline]
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::EVEN => write!(f, "EVEN"),
            Self::LINEAR_INCREASING => write!(f, "LINEAR_INCREASING"),
            Self::LINEAR_DECREASING => write!(f, "LINEAR_DECREASING"),
            Self::EXPONENTIAL => write!(f, "EXPONENTIAL"),
            Self::CUSTOM => write!(f, "CUSTOM"),
            Self::NullVal => write!(f, "NullVal"),
        }
    }
}
