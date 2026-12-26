use std::fs;
use std::path::Path;

use anyhow::{Context, Result};

/// Instrucciones soportadas por un `Roosterfile`.
#[derive(Debug, Clone)]
pub enum Instruction {
    From(String),
    Workdir(String),
    Copy { src: String, dst: String },
    Env { key: String, value: String },
    Run(String),
    Cmd(String),
}

/// Parsea un archivo `Roosterfile` línea por línea, ignorando comentarios `#` y líneas vacías.
pub fn parse_roosterfile(path: &Path) -> Result<Vec<Instruction>> {
    let content = fs::read_to_string(path)
        .with_context(|| format!("No se pudo leer el Roosterfile en {:?}", path))?;

    let mut instructions = Vec::new();

    for (idx, raw_line) in content.lines().enumerate() {
        let line_num = idx + 1;
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }

        let (keyword, rest) = split_first_token(trimmed).with_context(|| {
            format!("Línea {} inválida en Roosterfile: '{}'", line_num, trimmed)
        })?;

        let arg = rest.trim();
        if arg.is_empty() {
            anyhow::bail!(
                "Línea {}: la instrucción '{}' requiere argumentos",
                line_num,
                keyword
            );
        }

        match keyword.to_ascii_uppercase().as_str() {
            "FROM" => instructions.push(Instruction::From(arg.to_string())),
            "WORKDIR" => instructions.push(Instruction::Workdir(arg.to_string())),
            "COPY" => {
                let (src, dst) = split_first_token(arg).with_context(|| {
                    format!(
                        "Línea {}: COPY requiere <origen> <destino>",
                        line_num
                    )
                })?;
                let dst = dst.trim();
                if dst.is_empty() {
                    anyhow::bail!("Línea {}: COPY requiere <destino>", line_num);
                }
                instructions.push(Instruction::Copy {
                    src: src.to_string(),
                    dst: dst.to_string(),
                });
            }
            "ENV" => {
                let (key, value) = if let Some((k, v)) = arg.split_once('=') {
                    (k.trim(), v.trim())
                } else if let Some((k, v)) = split_first_token(arg) {
                    (k.trim(), v.trim())
                } else {
                    anyhow::bail!("Línea {}: ENV requiere <CLAVE>=<VALOR>", line_num);
                };
                if key.is_empty() {
                    anyhow::bail!("Línea {}: clave ENV vacía", line_num);
                }
                instructions.push(Instruction::Env {
                    key: key.to_string(),
                    value: value.trim_matches('"').to_string(),
                });
            }
            "RUN" => instructions.push(Instruction::Run(arg.to_string())),
            "CMD" => instructions.push(Instruction::Cmd(arg.to_string())),
            other => {
                anyhow::bail!(
                    "Línea {}: instrucción no soportada '{}'",
                    line_num,
                    other
                );
            }
        }
    }

    if instructions.is_empty() {
        anyhow::bail!("El Roosterfile está vacío");
    }

    Ok(instructions)
}

fn split_first_token(s: &str) -> Option<(&str, &str)> {
    let idx = s.find(char::is_whitespace)?;
    Some((&s[..idx], &s[idx..]))
}

