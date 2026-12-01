//! Structured REST API primitives: RFC 9457 `problem+json` errors and
//! single-source OpenAPI 3.1.0 route table & document generator
//! (governed by `rest-api-standards.sot.md`).

pub mod openapi;
pub mod problem;
pub mod standards;

pub use openapi::{
    API_ROUTES, ApiRouteDef, ApiSurface, ReleaseLine, openapi_document, openapi_json_pretty,
};
pub use problem::{FieldError, ProblemDetail, parse_json_body, problem_response};
