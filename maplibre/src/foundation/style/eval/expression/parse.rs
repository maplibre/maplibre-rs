//! Parsing of the JSON form of an expression into an [`Expression`], with the type checks and
//! annotations GL JS applies while parsing.

use serde_json::Value as Json;
use thiserror::Error;

use super::{
    ast::{
        Arithmetic, Coercion, Expression, FeatureProperty, Global, MathFunction, StringFunction,
    },
    value::{Type, Value},
};

mod annotate;
mod compound;
mod curves;
mod format;
mod operators;

pub(super) use annotate::Annotation;
pub use format::{FIELD, FORMATTED_START, IMAGE_PLACEHOLDER, SECTION};
pub use operators::is_expression;

/// Why an expression could not be parsed, with the path of the offending element.
#[derive(Error, Debug, Clone, PartialEq, Eq)]
#[error("{key}: {message}")]
pub struct ParseError {
    /// Path of the element within the expression, such as `[2][1]`; empty at the root.
    pub key: String,
    /// What was wrong with it.
    pub message: String,
}

/// Prefix of the property names under which a feature's state is stored.
pub const FEATURE_STATE_PREFIX: &str = "\u{1}state:";

impl ParseError {
    /// Whether the expression uses an operator the engine does not implement.
    pub fn is_unknown_operator(&self) -> bool {
        self.message.starts_with("Unknown expression")
    }
}

pub(super) type Result<T> = std::result::Result<T, ParseError>;

/// Parser state: the path being parsed and the variables in scope.
pub(super) struct Parser {
    pub(super) key: String,
    pub(super) scope: Vec<(String, Expression)>,
    /// Whether a `null` literal may stand where a typed value is expected. A lowered legacy
    /// function without a default falls back to `null`, which evaluates to nothing so the
    /// caller applies the property's own default; user-written expressions stay strict.
    pub(super) null_fallbacks: bool,
}

impl Parser {
    pub(super) fn new() -> Self {
        Self {
            key: String::new(),
            scope: Vec::new(),
            null_fallbacks: false,
        }
    }

    pub(super) fn for_legacy_function() -> Self {
        Self {
            null_fallbacks: true,
            ..Self::new()
        }
    }

    pub(super) fn error(&self, message: impl Into<String>) -> ParseError {
        ParseError {
            key: self.key.clone(),
            message: message.into(),
        }
    }

    #[inline(never)]
    pub(super) fn push_index_key(&mut self, index: usize) {
        use std::fmt::Write;
        if write!(self.key, "[{index}]").is_err() {}
    }

    /// Parses the element at `index` of the current array.
    pub(super) fn parse_at(
        &mut self,
        json: &Json,
        index: usize,
        expected: Option<&Type>,
    ) -> Result<Expression> {
        let length = self.key.len();
        self.push_index_key(index);
        let result = self.parse(json, expected);
        self.key.truncate(length);
        result
    }

    /// Parses `json`, wrapping it in the assertion or coercion `expected` calls for.
    pub(super) fn parse(&mut self, json: &Json, expected: Option<&Type>) -> Result<Expression> {
        self.parse_with(json, expected, Annotation::Assert)
    }

    /// Parses `json` with the given way of fitting it to `expected`.
    pub(super) fn parse_with(
        &mut self,
        json: &Json,
        expected: Option<&Type>,
        annotation: Annotation,
    ) -> Result<Expression> {
        let parsed = self.parse_bare(json, expected)?;
        let annotated = self.annotate(parsed, expected, annotation)?;
        self.fold(annotated)
    }

    /// Parses the element at `index` of the current array, checking its type without
    /// wrapping it.
    pub(super) fn parse_unwrapped_at(
        &mut self,
        json: &Json,
        index: usize,
        expected: Option<&Type>,
    ) -> Result<Expression> {
        let length = self.key.len();
        self.push_index_key(index);
        let result = self.parse_with(json, expected, Annotation::Omit);
        self.key.truncate(length);
        result
    }

    fn parse_bare(&mut self, json: &Json, expected: Option<&Type>) -> Result<Expression> {
        match json {
            Json::Null | Json::Bool(_) | Json::Number(_) | Json::String(_) => {
                Ok(Expression::Literal(Value::from_json(json)))
            }
            Json::Object(_) => {
                Err(self.error("Bare objects invalid. Use [\"literal\", {...}] instead."))
            }
            Json::Array(items) => {
                let Some(first) = items.first() else {
                    return Err(self.error("Expected an array with at least one element."));
                };
                let Some(operator) = first.as_str() else {
                    return Err(self.error(format!(
                        "Expression name must be a string, but found {} instead. If you wanted a literal array, use [\"literal\", [...]].",
                        json_kind(first)
                    )));
                };
                self.parse_operator(operator, items, expected)
            }
        }
    }

    fn parse_operator(
        &mut self,
        operator: &str,
        items: &[Json],
        expected: Option<&Type>,
    ) -> Result<Expression> {
        let args = items.get(1..).unwrap_or(&[]);
        // The expected type seeds the output type of branches and ramps; `value` says nothing.
        let output = expected.filter(|expected| **expected != Type::Value);
        if let Some(expr) = self.parse_nullary_operator(operator, args)? {
            return Ok(expr);
        }
        if let Some(expr) = self.parse_control_or_collection(operator, args, expected, output)? {
            return Ok(expr);
        }
        self.parse_math_or_string_operator(operator, args)
    }

    fn parse_nullary_operator(&self, operator: &str, args: &[Json]) -> Result<Option<Expression>> {
        let expr = match operator {
            "zoom" => Expression::Global(Global::Zoom),
            "pitch" => Expression::Global(Global::Pitch),
            "bearing" => Expression::Global(Global::Bearing),
            "elevation" => Expression::Global(Global::Elevation),
            "heatmap-density" => Expression::Global(Global::HeatmapDensity),
            "line-progress" => Expression::Global(Global::LineProgress),
            "accumulated" => Expression::Accumulated,
            "id" => Expression::Feature(FeatureProperty::Id),
            "geometry-type" => Expression::Feature(FeatureProperty::GeometryType),
            "properties" => Expression::Feature(FeatureProperty::Properties),
            "pi" => Expression::Literal(Value::Number(std::f64::consts::PI)),
            "e" => Expression::Literal(Value::Number(std::f64::consts::E)),
            "ln2" => Expression::Literal(Value::Number(std::f64::consts::LN_2)),
            _ => return Ok(None),
        };
        self.nullary(args, expr).map(Some)
    }

    fn parse_control_or_collection(
        &mut self,
        operator: &str,
        args: &[Json],
        expected: Option<&Type>,
        output: Option<&Type>,
    ) -> Result<Option<Expression>> {
        let expr = match operator {
            "literal" => self.parse_literal_expr(args)?,
            "format" => self.parse_format(args)?,
            "get" | "has" => self.parse_lookup(operator, args)?,
            // A feature's state is kept among its properties under a reserved name, so a
            // host that sets state writes properties and every property path reads it.
            "feature-state" => match args {
                [Json::String(key)] => self.parse_lookup(
                    "get",
                    &[Json::String(format!("{FEATURE_STATE_PREFIX}{key}"))],
                )?,
                _ => {
                    return Err(
                        self.error("Expected 1 string argument, but found a different shape.")
                    )
                }
            },
            "global-state" => match args {
                [Json::String(key)] => Expression::GlobalState(key.clone()),
                _ => return Err(self.error("Expected 1 argument, but found a different shape.")),
            },
            "var" => self.parse_var(args)?,
            "let" => self.parse_let(args, expected)?,
            "case" => self.parse_case(args, output)?,
            "match" => self.parse_match(args, output)?,
            "coalesce" => self.parse_coalesce(args, output)?,
            "step" => self.parse_step(args, output)?,
            "interpolate" | "interpolate-lab" | "interpolate-hcl" => {
                self.parse_interpolate(operator, args, output)?
            }
            "==" | "!=" | "<" | "<=" | ">" | ">=" => self.parse_comparison(operator, args)?,
            "all" | "any" => {
                let operands = self.parse_varargs(args, &Type::Boolean)?;
                if operator == "all" {
                    Expression::All(operands)
                } else {
                    Expression::Any(operands)
                }
            }
            "!" => Expression::Not(Box::new(self.parse_single(args, &Type::Boolean)?)),
            "collator" => self.parse_collator(args)?,
            "within" => self.parse_geometry(args, true)?,
            "distance" => self.parse_geometry(args, false)?,
            "number-format" => self.parse_number_format(args)?,
            "resolved-locale" => {
                Expression::ResolvedLocale(Box::new(self.parse_single(args, &Type::Collator)?))
            }
            "is-supported-script" => {
                Expression::IsSupportedScript(Box::new(self.parse_single(args, &Type::String)?))
            }
            "in" => self.parse_in(args)?,
            "index-of" => self.parse_index_of(args)?,
            "slice" => self.parse_slice(args)?,
            "length" => self.parse_length(args)?,
            "at" => self.parse_at_operator(args)?,
            "split" => self.parse_split(args)?,
            "join" => self.parse_join(args)?,
            _ => return Ok(None),
        };
        Ok(Some(expr))
    }

    fn parse_literal_expr(&self, args: &[Json]) -> Result<Expression> {
        let [first] = args else {
            return Err(self.error(format!(
                "'literal' expression requires exactly one argument, but found {} instead.",
                args.len()
            )));
        };
        Ok(Expression::Literal(Value::from_json(first)))
    }

    fn parse_math_or_string_operator(
        &mut self,
        operator: &str,
        args: &[Json],
    ) -> Result<Expression> {
        const MATH_OPS: &[(&str, MathFunction)] = &[
            ("sqrt", MathFunction::Sqrt),
            ("ln", MathFunction::Ln),
            ("log10", MathFunction::Log10),
            ("log2", MathFunction::Log2),
            ("sin", MathFunction::Sin),
            ("cos", MathFunction::Cos),
            ("tan", MathFunction::Tan),
            ("asin", MathFunction::Asin),
            ("acos", MathFunction::Acos),
            ("atan", MathFunction::Atan),
            ("abs", MathFunction::Abs),
            ("round", MathFunction::Round),
            ("floor", MathFunction::Floor),
            ("ceil", MathFunction::Ceil),
        ];
        if let Some((_, function)) = MATH_OPS.iter().find(|&&(name, _)| name == operator) {
            return Ok(Expression::Math {
                function: *function,
                operand: Box::new(self.parse_single(args, &Type::Number)?),
            });
        }
        if let Some(result) = self.parse_arithmetic_or_coercion(operator, args) {
            return result;
        }
        match operator {
            "error" => Ok(Expression::Error(Box::new(
                self.parse_single(args, &Type::String)?,
            ))),
            "image" => Ok(Expression::Image(Box::new(
                self.parse_single(args, &Type::String)?,
            ))),
            "to-rgba" => Ok(Expression::ToRgba(Box::new(
                self.parse_single(args, &Type::Color)?,
            ))),
            "rgb" => Ok(Expression::Rgba(self.parse_exactly(args, 3, &Type::Number)?)),
            "rgba" => Ok(Expression::Rgba(self.parse_exactly(args, 4, &Type::Number)?)),
            "concat" => Ok(Expression::Concat(self.parse_varargs(args, &Type::Value)?)),
            "upcase" | "downcase" => Ok(Expression::StringCase {
                function: if operator == "upcase" {
                    StringFunction::Upcase
                } else {
                    StringFunction::Downcase
                },
                operand: Box::new(self.parse_single(args, &Type::String)?),
            }),
            _ => Err(self.error(format!(
                "Unknown expression \"{operator}\". If you wanted a literal array, use [\"literal\", [...]]."
            ))),
        }
    }

    fn parse_arithmetic_or_coercion(
        &mut self,
        operator: &str,
        args: &[Json],
    ) -> Option<Result<Expression>> {
        Some(match operator {
            "+" => self.parse_arithmetic(Arithmetic::Add, args, None),
            "*" => self.parse_arithmetic(Arithmetic::Multiply, args, None),
            "-" => match args.len() {
                1 | 2 => self.parse_arithmetic(Arithmetic::Subtract, args, None),
                found => Err(self.error(format!(
                    "Expected 1 or 2 arguments, but found {found} instead."
                ))),
            },
            "/" => self.parse_arithmetic(Arithmetic::Divide, args, Some(2)),
            "%" => self.parse_arithmetic(Arithmetic::Remainder, args, Some(2)),
            "^" => self.parse_arithmetic(Arithmetic::Power, args, Some(2)),
            "min" | "max" => {
                self.parse_varargs(args, &Type::Number)
                    .map(|operands| Expression::MinMax {
                        max: operator == "max",
                        operands,
                    })
            }
            "typeof" => self
                .parse_single(args, &Type::Value)
                .map(|operand| Expression::TypeOf(Box::new(operand))),
            "number" | "string" | "boolean" | "object" => {
                let required = match operator {
                    "number" => Type::Number,
                    "string" => Type::String,
                    "boolean" => Type::Boolean,
                    _ => Type::Object,
                };
                self.parse_at_least_one(args, &Type::Value)
                    .map(|operands| Expression::Assert { required, operands })
            }
            "array" => self.parse_array_assertion(args),
            "to-number" | "to-color" => {
                self.parse_at_least_one(args, &Type::Value)
                    .map(|operands| Expression::Coerce {
                        coercion: if operator == "to-number" {
                            Coercion::Number
                        } else {
                            Coercion::Color
                        },
                        operands,
                    })
            }
            "to-string" | "to-boolean" => {
                let [first] = args else {
                    return Some(Err(self.error("Expected one argument.")));
                };
                self.parse_at(first, 1, Some(&Type::Value))
                    .map(|operand| Expression::Coerce {
                        coercion: if operator == "to-string" {
                            Coercion::String
                        } else {
                            Coercion::Boolean
                        },
                        operands: vec![operand],
                    })
            }
            _ => return None,
        })
    }

    fn nullary(&self, args: &[Json], expression: Expression) -> Result<Expression> {
        if !args.is_empty() {
            return Err(self.error(format!(
                "Expected 0 arguments, but found {} instead.",
                args.len()
            )));
        }
        Ok(expression)
    }

    pub(super) fn parse_single(&mut self, args: &[Json], expected: &Type) -> Result<Expression> {
        let [first] = args else {
            return Err(self.error(format!(
                "Expected 1 argument, but found {} instead.",
                args.len()
            )));
        };
        self.parse_at(first, 1, Some(expected))
    }

    pub(super) fn parse_exactly(
        &mut self,
        args: &[Json],
        count: usize,
        expected: &Type,
    ) -> Result<Vec<Expression>> {
        if args.len() != count {
            return Err(self.error(format!(
                "Expected {count} arguments, but found {} instead.",
                args.len()
            )));
        }
        self.parse_varargs(args, expected)
    }

    fn parse_at_least_one(&mut self, args: &[Json], expected: &Type) -> Result<Vec<Expression>> {
        if args.is_empty() {
            return Err(self.error("Expected at least one argument."));
        }
        self.parse_varargs(args, expected)
    }

    pub(super) fn parse_varargs(
        &mut self,
        args: &[Json],
        expected: &Type,
    ) -> Result<Vec<Expression>> {
        args.iter()
            .enumerate()
            .map(|(offset, arg)| self.parse_at(arg, offset + 1, Some(expected)))
            .collect()
    }
}

/// The JSON kind name GL JS uses in its messages.
pub(super) fn json_kind(json: &Json) -> &'static str {
    match json {
        Json::Null => "null",
        Json::Bool(_) => "boolean",
        Json::Number(_) => "number",
        Json::String(_) => "string",
        Json::Array(_) => "array",
        Json::Object(_) => "object",
    }
}
