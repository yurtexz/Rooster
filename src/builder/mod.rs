pub mod parser;

use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};

use crate::sandbox::isolation::RoosterContainerProfile;
use crate::sandbox::job::RoosterJob;
use crate::sandbox::runner::{launch_container_process, RunnerConfig};
use crate::storage::{copy_dir_recursive, rooster_root_dir, ImageConfig, StorageManager};
use parser::{parse_roosterfile, Instruction};

struct BuildGuard {
    build_dir: PathBuf,
    profile_name: Option<String>,
}

impl Drop for BuildGuard {
    fn drop(&mut self) {
        if let Some(ref name) = self.profile_name {
            let _ = RoosterContainerProfile::cleanup(name);
        }
        if self.build_dir.exists() {
            let _ = fs::remove_dir_all(&self.build_dir);
        }
    }
}

/// Construye una imagen a partir de `<context_dir>/Roosterfile` y la registra como `<tag>`.
pub fn build_image(tag: &str, context_dir: &Path, storage: &StorageManager) -> Result<()> {
    if !context_dir.is_dir() {
        anyhow::bail!("El directorio de contexto {:?} no existe", context_dir);
    }

    let roosterfile_path = context_dir.join("Roosterfile");
    let instructions = parse_roosterfile(&roosterfile_path)?;
    let total_steps = instructions.len();

    let build_id = unique_build_id();
    let build_dir = rooster_root_dir()?.join(format!("build_{}", build_id));
    let build_rootfs = build_dir.join("rootfs");
    fs::create_dir_all(&build_rootfs)
        .with_context(|| format!("No se pudo crear directorio temporal {:?}", build_rootfs))?;

    let mut guard = BuildGuard {
        build_dir: build_dir.clone(),
        profile_name: None,
    };

    let mut env_vars: BTreeMap<String, String> = BTreeMap::new();
    let mut current_workdir: Option<String> = None;
    let mut default_cmd: Option<String> = None;
    let mut has_from = false;

    for (idx, instr) in instructions.into_iter().enumerate() {
        let step_num = idx + 1;

        match instr {
            Instruction::From(base_image) => {
                println!("[Step {}/{}] FROM {}", step_num, total_steps, base_image);
                if step_num != 1 {
                    anyhow::bail!("FROM debe ser la primera instrucción del Roosterfile");
                }
                let base_rootfs = storage.image_rootfs_dir(&base_image);
                if !base_rootfs.is_dir() {
                    anyhow::bail!(
                        "La imagen base '{}' no existe en {:?}. Ejecuta 'rooster init {} ...' primero.",
                        base_image,
                        base_rootfs,
                        base_image
                    );
                }

                // Heredar metadatos de la imagen base si existen.
                let base_cfg = storage.load_image_config(&base_image)?;
                env_vars = base_cfg.env;
                current_workdir = base_cfg.workdir;
                default_cmd = base_cfg.cmd;

                copy_dir_recursive(&base_rootfs, &build_rootfs).with_context(|| {
                    format!("Error clonando imagen base '{}' hacia {:?}", base_image, build_rootfs)
                })?;
                has_from = true;
            }

            Instruction::Workdir(dir) => {
                ensure_from(has_from)?;
                println!("[Step {}/{}] WORKDIR {}", step_num, total_steps, dir);
                let normalized = normalize_relative_subpath(&dir)?;
                let target = build_rootfs.join(&normalized);
                fs::create_dir_all(&target)
                    .with_context(|| format!("No se pudo crear WORKDIR {:?}", target))?;
                current_workdir = Some(normalized.to_string_lossy().into_owned());
            }

            Instruction::Copy { src, dst } => {
                ensure_from(has_from)?;
                println!("[Step {}/{}] COPY {} {}", step_num, total_steps, src, dst);

                let src_rel = normalize_relative_subpath(&src)?;
                let src_path = context_dir.join(&src_rel);
                if !src_path.exists() {
                    anyhow::bail!("COPY: no existe el origen {:?} en el contexto", src_path);
                }

                let dst_base = resolve_container_dst(
                    &build_rootfs,
                    current_workdir.as_deref(),
                    &dst,
                )?;

                if src_path.is_dir() {
                    fs::create_dir_all(&dst_base)?;
                    copy_dir_recursive(&src_path, &dst_base)?;
                } else {
                    let target_file = if dst.ends_with('/') || dst.ends_with('\\') || dst == "." {
                        fs::create_dir_all(&dst_base)?;
                        let file_name = src_path
                            .file_name()
                            .context("Nombre de archivo origen inválido")?;
                        dst_base.join(file_name)
                    } else {
                        if let Some(parent) = dst_base.parent() {
                            fs::create_dir_all(parent)?;
                        }
                        dst_base
                    };
                    fs::copy(&src_path, &target_file).with_context(|| {
                        format!("Error copiando {:?} hacia {:?}", src_path, target_file)
                    })?;
                }
            }

            Instruction::Env { key, value } => {
                ensure_from(has_from)?;
                println!("[Step {}/{}] ENV {}={}", step_num, total_steps, key, value);
                env_vars.insert(key, value);
            }

            Instruction::Run(cmd) => {
                ensure_from(has_from)?;
                println!("[Step {}/{}] RUN {}", step_num, total_steps, cmd);

                let job = RoosterJob::new(&build_id)?;
                job.set_limits(None, None)?;

                let profile = RoosterContainerProfile::create_or_open(&build_id)?;
                guard.profile_name = Some(profile.name().to_string());
                profile.grant_rootfs_access(&build_rootfs)?;

                let runner_cfg = RunnerConfig {
                    command_line: &cmd,
                    rootfs: &build_rootfs,
                    workdir: current_workdir.as_deref(),
                    env_vars: &env_vars,
                    allow_network: true,
                };

                let proc = launch_container_process(&profile, &job, &runner_cfg)?;
                let exit_code = proc.wait()?;
                if exit_code != 0 {
                    anyhow::bail!(
                        "La instrucción 'RUN {}' falló con código de salida {}",
                        cmd,
                        exit_code
                    );
                }
            }

            Instruction::Cmd(cmd) => {
                ensure_from(has_from)?;
                println!("[Step {}/{}] CMD {}", step_num, total_steps, cmd);
                default_cmd = Some(cmd);
            }
        }
    }

    let image_cfg = ImageConfig {
        env: env_vars,
        workdir: current_workdir,
        cmd: default_cmd,
    };

    let dest = storage.save_built_image(tag, &build_rootfs, &image_cfg)?;
    println!("[rooster] Imagen '{}' construida correctamente en {:?}.", tag, dest);

    Ok(())
}

fn ensure_from(has_from: bool) -> Result<()> {
    if !has_from {
        anyhow::bail!("El Roosterfile debe comenzar con una instrucción FROM");
    }
    Ok(())
}

/// Normaliza una ruta relativa dentro del contenedor/contexto bloqueando `..` y prefijos de unidad.
fn normalize_relative_subpath(raw: &str) -> Result<PathBuf> {
    let trimmed = raw.trim().trim_start_matches(['/', '\\']);
    let mut clean = PathBuf::new();
    for comp in Path::new(trimmed).components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir => {
                anyhow::bail!("Ruta inválida '{}': no se permite path traversal ('..')", raw);
            }
            Component::RootDir | Component::Prefix(_) => {
                anyhow::bail!("Ruta inválida '{}': debe ser relativa al contenedor", raw);
            }
        }
    }
    Ok(clean)
}

fn resolve_container_dst(
    rootfs: &Path,
    workdir: Option<&str>,
    dst: &str,
) -> Result<PathBuf> {
    let trimmed = dst.trim();
    if trimmed.starts_with('/') || trimmed.starts_with('\\') {
        let rel = normalize_relative_subpath(trimmed)?;
        Ok(rootfs.join(rel))
    } else {
        let rel = normalize_relative_subpath(trimmed)?;
        let base = match workdir {
            Some(wd) => rootfs.join(wd),
            None => rootfs.to_path_buf(),
        };
        Ok(base.join(rel))
    }
}

fn unique_build_id() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("b{:x}", nanos & 0xFFFF_FFFF_FFFF)
}

