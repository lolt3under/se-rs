pub mod fuzzy;
pub mod regex;
pub mod semantic;
pub mod simd;

pub use fuzzy::FuzzyMatcher;
pub use regex::{AtEnd, Flags, StructuralRegex};
pub use semantic::SemanticMatcher;
