// src/lib.rs

pub mod ast;
pub mod codegen;
pub mod desugar;
pub mod driver;
pub mod error;
pub mod flow;
pub mod free_names;
pub mod lexer;
pub mod liveness;
pub mod parser;
pub mod resolver;
pub mod span;
pub mod type_inference;
