#![doc = include_str!("../README.md")]

pub mod errors;
pub mod gfa;
pub mod line;
mod macros;
pub mod optional_field;

#[cfg(test)]
mod roundtrip_tests;
