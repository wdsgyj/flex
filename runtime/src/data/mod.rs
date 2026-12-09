//! Binding-internal, immutable FlexBuffers data core. No public dynamic value.
#[allow(clippy::missing_safety_doc)] // Foreign-pointer contract lives in the C header.
pub mod abi;
mod builder;
pub(crate) mod reader;
mod wire;
#[allow(clippy::missing_safety_doc)]
pub mod writer;

pub use builder::{ListBuilder, MapBuilder, build_list, build_map};
pub use reader::{FlexBytes, FlexFloat64List, FlexInt64List, FlexList, FlexMap, FlexString};

#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    ResourceExhausted = 13,
    InvalidHandle = 17,
    AbiMismatch = 19,
    InvalidData = 20,
    UnsupportedType = 21,
    TypeMismatch = 22,
    MissingKey = 23,
    IndexOutOfRange = 24,
    InvalidString = 25,
    DuplicateKey = 26,
    BuilderEnded = 27,
    BuilderScope = 28,
    BuilderAborted = 29,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

#[repr(u32)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FlexType {
    Null = 0,
    Bool = 1,
    Int64 = 2,
    Float64 = 3,
    String = 4,
    Bytes = 5,
    Map = 6,
    List = 7,
    Int64List = 8,
    Float64List = 9,
}

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub max_bytes: usize,
    pub max_depth: usize,
    pub max_elements: usize,
    /// Work includes repeated references, key comparisons, and UTF-8 scans.
    pub max_work: usize,
}

impl Default for Limits {
    fn default() -> Self {
        let config = crate::resources::current();
        Self {
            max_bytes: config.data.max_bytes,
            max_depth: config.data.max_depth,
            max_elements: config.data.max_elements,
            max_work: config.data.max_work,
        }
    }
}

impl Limits {
    pub(crate) fn check(self) -> Result<Self> {
        if self.max_bytes == 0
            || self.max_bytes > isize::MAX as usize
            || self.max_depth == 0
            || self.max_depth > u32::MAX as usize
            || self.max_elements == 0
            || self.max_work == 0
        {
            Err(Error::InvalidData)
        } else {
            Ok(self)
        }
    }
}

pub(crate) fn valid_key(key: &str) -> Result<()> {
    if key.as_bytes().contains(&0) {
        Err(Error::InvalidString)
    } else {
        Ok(())
    }
}

#[cfg(all(unix, not(target_os = "ios")))]
pub(crate) use builder::inline;
