//! The content layer of pdfty: what a page draws.
//!
//! [`ops`] reads and writes content stream operators, [`color`] converts
//! colors to RGB, and [`interp`] runs a page's content against a
//! [`interp::Device`].

pub mod color;
pub mod font;
mod function;
mod icc;
pub mod image;
pub mod interp;
pub mod ops;
pub mod shading;
mod stream;
pub mod text;
pub mod text_flow;
