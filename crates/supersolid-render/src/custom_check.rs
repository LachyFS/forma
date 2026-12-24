//! Fast diagnostics for custom WGSL surface code. naga parses and validates
//! the body inside the same module the renderer compiles, without a GPU, so
//! the code editor can mark errors while the user types.
use supersolid_core::shader_code;

/// One problem in a custom surface body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShaderDiagnostic {
    /// 1-based line in the body.
    pub line: u32,
    /// 1-based byte column of the start of the marked range.
    pub column: u32,
    /// Byte length of the marked range; zero marks the whole line.
    pub length: u32,
    pub message: String,
    /// Errors stop the code from compiling. Warnings (malformed `@ui`
    /// annotations) only hide a slider.
    pub error: bool,
}

/// Every diagnostic for `code`, ordered by position. An empty list means the
/// renderer will accept the code. Browser builds only check `@ui`
/// annotations; the browser reports compile errors when the code is applied.
pub fn check_custom_wgsl(code: &str) -> Vec<ShaderDiagnostic> {
    let (_, issues) = shader_code::parse_params(code);
    let mut diagnostics: Vec<ShaderDiagnostic> = issues
        .into_iter()
        .map(|issue| ShaderDiagnostic {
            line: issue.line as u32,
            column: 1,
            length: 0,
            message: issue.message,
            error: false,
        })
        .collect();
    if code.len() > supersolid_core::MAX_SHADER_BYTES {
        diagnostics.push(ShaderDiagnostic {
            line: 1,
            column: 1,
            length: 0,
            message: format!(
                "Custom code is limited to {} KB",
                supersolid_core::MAX_SHADER_BYTES / 1024
            ),
            error: true,
        });
        return diagnostics;
    }
    #[cfg(not(target_family = "wasm"))]
    diagnostics.extend(naga_diagnostics(code));
    diagnostics.sort_by_key(|diagnostic| (diagnostic.line, diagnostic.column, !diagnostic.error));
    diagnostics
}

#[cfg(not(target_family = "wasm"))]
fn naga_diagnostics(code: &str) -> Vec<ShaderDiagnostic> {
    use naga::valid::{Capabilities, ValidationFlags, Validator};
    let source = crate::material::wgsl_source(&[code]);
    let (header, _) = crate::material::wgsl_custom_function(0, code);
    let body = source.find(&header).map_or(0, |at| at + header.len());
    let locate = |span: naga::Span, message: String| {
        locate_in_body(code, body, span.to_range().unwrap_or(0..0), message)
    };
    let module = match naga::front::wgsl::parse_str(&source) {
        Ok(module) => module,
        Err(error) => {
            let mut message = error.message().to_string();
            let mut span = naga::Span::default();
            if let Some((label_span, label)) = error.labels().next() {
                span = label_span;
                if !label.is_empty() && !message.contains(label) {
                    message = format!("{message}: {label}");
                }
            }
            return vec![locate(span, message)];
        }
    };
    match Validator::new(ValidationFlags::all(), Capabilities::empty()).validate(&module) {
        Ok(_) => Vec::new(),
        Err(error) => {
            // The innermost cause names the actual problem; the outer
            // layers only name the function and expression.
            let mut message = error.as_inner().to_string();
            let mut cause: Option<&dyn std::error::Error> =
                std::error::Error::source(error.as_inner());
            while let Some(inner) = cause {
                message = inner.to_string();
                cause = inner.source();
            }
            // Prefer the innermost span inside the body.
            let span = error
                .spans()
                .filter(|(span, _)| span.to_range().is_some_and(|r| r.start >= body))
                .last()
                .or_else(|| error.spans().next())
                .map_or(naga::Span::default(), |(span, _)| *span);
            vec![locate(span, message)]
        }
    }
}

/// Map a byte range of the assembled module to the body's own lines. Ranges
/// outside the body (the parameter prelude, the renderer) land on line 1.
fn locate_in_body(
    code: &str,
    body: usize,
    range: std::ops::Range<usize>,
    message: String,
) -> ShaderDiagnostic {
    let inside = range.start >= body && range.start <= body + code.len();
    if !inside {
        return ShaderDiagnostic {
            line: 1,
            column: 1,
            length: 0,
            message,
            error: true,
        };
    }
    let offset = range.start - body;
    let before = &code[..offset.min(code.len())];
    let line = before.matches('\n').count() as u32 + 1;
    let line_start = before.rfind('\n').map_or(0, |at| at + 1);
    let line_end = code[offset.min(code.len())..]
        .find('\n')
        .map_or(code.len(), |at| offset + at);
    let length = range.end.saturating_sub(range.start).min(line_end - offset);
    ShaderDiagnostic {
        line,
        column: (offset - line_start) as u32 + 1,
        length: length as u32,
        message,
        error: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_code_has_no_diagnostics() {
        assert_eq!(
            check_custom_wgsl(
                "surface.color = vec3(ss_noise(input.generated, 4.0, 3.0, 0.5, 0.0));"
            ),
            Vec::new()
        );
    }

    #[test]
    fn errors_point_at_the_body_line() {
        let code = "let a = 1.0;\nsurface.color = vec3(a);\nsurface.roughness = missing_value;\n";
        let diagnostics = check_custom_wgsl(code);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        let error = &diagnostics[0];
        assert!(error.error);
        assert_eq!(error.line, 3, "{error:?}");
        assert_eq!(error.column, 21, "{error:?}");
        assert_eq!(error.length, "missing_value".len() as u32);
    }

    #[test]
    fn type_errors_are_found_by_validation() {
        let code = "// @ui float scale 1..20 = 8\nsurface.color = vec3(scale);\nsurface.roughness = vec3(1.0);\n";
        let diagnostics = check_custom_wgsl(code);
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert_eq!(diagnostics[0].line, 3, "{diagnostics:?}");
    }

    #[test]
    fn annotation_problems_are_warnings() {
        let diagnostics =
            check_custom_wgsl("// @ui float scale 20..1 = 8\nsurface.color = vec3(0.5);\n");
        assert_eq!(diagnostics.len(), 1, "{diagnostics:?}");
        assert!(!diagnostics[0].error);
        assert_eq!(diagnostics[0].line, 1);
    }

    /// The core crate keeps its own list, because it does not depend on naga.
    #[test]
    fn every_word_the_compiler_reserves_is_refused_as_a_parameter() {
        for word in naga::keywords::wgsl::RESERVED {
            let (params, issues) =
                shader_code::parse_params(&format!("// @ui float {word} 0..1 = 0.5"));
            assert!(params.is_empty() && issues.len() == 1, "{word} is accepted");
        }
    }
}
