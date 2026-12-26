mod builder;
mod cli;
mod sandbox;
mod storage;

use std::path::Path;

use anyhow::{Context, Result};
use clap::Parser;

use cli::{Cli, Commands};
use sandbox::isolation::RoosterContainerProfile;
use sandbox::job::RoosterJob;
use sandbox::runner::{launch_container_process, RunnerConfig};
use storage::{ContainerMetadata, ContainerState, StorageManager};

fn main() -> Result<()> {
    let cli = Cli::parse();
    let storage = StorageManager::new()?;

    match cli.command {
        Commands::Init { name, source } => {
            println!("[rooster] Inicializando imagen '{}' desde '{}'...", name, source);
            let dest = storage.init_image(&name, &source)?;
            println!("[rooster] Imagen '{}' lista en {:?}.", name, dest);
        }

        Commands::Build { tag, context } => {
            builder::build_image(&tag, Path::new(&context), &storage)?;
        }

        Commands::Run {
            mem,
            cpu,
            net,
            volumes,
            name,
            image,
            command,
        } => {
            let mem_bytes = mem.as_deref().map(parse_memory_limit).transpose()?;
            let image_cfg = storage.load_image_config(&image)?;

            let cmd_line = if !command.is_empty() {
                join_windows_args(&command)
            } else if let Some(default_cmd) = image_cfg.cmd.clone() {
                default_cmd
            } else {
                anyhow::bail!(
                    "No se especificó un comando y la imagen '{}' no define CMD en image.json",
                    image
                );
            };

            let container_id = generate_container_id();
            let container_name = name.unwrap_or_else(|| container_id.clone());

            let rootfs = storage.prepare_container_rootfs(&container_id, &image)?;

            let job = RoosterJob::new(&container_id)?;
            job.set_limits(mem_bytes, cpu)?;

            let profile = RoosterContainerProfile::create_or_open(&container_id)?;
            profile.grant_rootfs_access(&rootfs)?;

            let mut mounted_paths = Vec::new();
            for vol_spec in &volumes {
                let (host_abs, mount_point) = storage.mount_volume(&rootfs, vol_spec)?;
                profile.grant_rootfs_access(&host_abs)?;
                mounted_paths.push(mount_point.to_string_lossy().into_owned());
            }

            let meta = ContainerMetadata {
                id: container_id.clone(),
                name: container_name,
                image: image.clone(),
                command: cmd_line.clone(),
                state: ContainerState::Created,
                pid: None,
                appcontainer_profile: profile.name().to_string(),
                created_at: format_utc_timestamp(),
                rootfs_path: rootfs.to_string_lossy().into_owned(),
                volumes: mounted_paths,
            };
            storage.save_container_metadata(&meta)?;

            let runner_cfg = RunnerConfig {
                command_line: &cmd_line,
                rootfs: &rootfs,
                workdir: image_cfg.workdir.as_deref(),
                env_vars: &image_cfg.env,
                allow_network: net,
            };
            let proc = launch_container_process(&profile, &job, &runner_cfg)?;
            storage.update_container_state(&container_id, ContainerState::Running, Some(proc.pid()))?;

            let exit_code = proc.wait()?;
            storage.update_container_state(&container_id, ContainerState::Stopped, None)?;
            println!(
                "[rooster] Contenedor '{}' finalizado (código de salida: {}).",
                container_id, exit_code
            );
        }

        Commands::Ps { running } => {
            let containers = storage.list_containers(false)?;
            if containers.is_empty() {
                println!("No hay contenedores registrados.");
                return Ok(());
            }

            println!(
                "{:<22} {:<18} {:<18} {:<12} {}",
                "ID", "IMAGEN", "ESTADO", "MEMORIA", "COMANDO"
            );
            println!("{}", "-".repeat(100));

            for c in containers {
                let (live_state, mem_display, is_active) =
                    match RoosterJob::open(&c.id).and_then(|j| j.query_stats()) {
                        Ok(stats) if stats.active_processes > 0 => (
                            format!("Running ({}p)", stats.active_processes),
                            format_bytes(stats.peak_memory_bytes),
                            true,
                        ),
                        _ => ("Stopped".to_string(), "-".to_string(), false),
                    };

                if running && !is_active {
                    continue;
                }

                println!(
                    "{:<22} {:<18} {:<18} {:<12} {}",
                    truncate(&c.id, 20),
                    truncate(&c.image, 16),
                    live_state,
                    mem_display,
                    truncate(&c.command, 32)
                );
            }
        }

        Commands::Stop { id } => {
            let _ = storage.load_container_metadata(&id)?;
            let job = RoosterJob::open(&id)
                .with_context(|| format!("El contenedor '{}' no tiene un Job Object activo", id))?;
            job.terminate(1)?;
            storage.update_container_state(&id, ContainerState::Stopped, None)?;
            println!(
                "[rooster] Contenedor '{}' detenido instantáneamente (TerminateJobObject).",
                id
            );
        }

        Commands::Rm { id } => {
            let meta = storage.load_container_metadata(&id)?;

            // Si el contenedor sigue corriendo, lo detenemos primero mediante TerminateJobObject.
            if let Ok(job) = RoosterJob::open(&id) {
                if let Ok(stats) = job.query_stats() {
                    if stats.active_processes > 0 {
                        println!("[rooster] Deteniendo contenedor '{}' antes de eliminar...", id);
                        job.terminate(1)?;
                    }
                }
            }

            let _ = RoosterContainerProfile::cleanup(&meta.appcontainer_profile);
            storage.remove_container(&id)?;
            println!("[rooster] Contenedor '{}' eliminado.", id);
        }

        Commands::Images => {
            let images = storage.list_images()?;
            if images.is_empty() {
                println!("No hay imágenes registradas.");
                return Ok(());
            }

            println!("{:<24} {:<12} {}", "IMAGE", "ROOSTERFILE", "PATH");
            println!("{}", "-".repeat(80));
            for img in images {
                println!(
                    "{:<24} {:<12} {}",
                    truncate(&img.name, 22),
                    if img.has_config { "yes" } else { "no" },
                    img.path.display()
                );
            }
        }

        Commands::Rmi { name } => {
            storage.remove_image(&name)?;
            println!("[rooster] Imagen '{}' eliminada.", name);
        }
    }

    Ok(())
}

fn join_windows_args(args: &[String]) -> String {
    args.iter()
        .map(|arg| {
            if arg.is_empty() || arg.contains([' ', '\t', '"']) {
                let escaped = arg.replace('"', "\\\"");
                format!("\"{}\"", escaped)
            } else {
                arg.clone()
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn format_bytes(bytes: usize) -> String {
    if bytes == 0 {
        return "-".to_string();
    }
    const MB: f64 = 1024.0 * 1024.0;
    const KB: f64 = 1024.0;
    if bytes as f64 >= MB {
        format!("{:.1} MB", bytes as f64 / MB)
    } else {
        format!("{:.0} KB", bytes as f64 / KB)
    }
}

fn parse_memory_limit(raw: &str) -> Result<usize> {
    let trimmed = raw.trim();
    let upper = trimmed.to_ascii_uppercase();
    let (num_str, mult): (&str, usize) = if let Some(s) = upper.strip_suffix('G') {
        (s, 1024 * 1024 * 1024)
    } else if let Some(s) = upper.strip_suffix("GB") {
        (s, 1024 * 1024 * 1024)
    } else if let Some(s) = upper.strip_suffix('M') {
        (s, 1024 * 1024)
    } else if let Some(s) = upper.strip_suffix("MB") {
        (s, 1024 * 1024)
    } else if let Some(s) = upper.strip_suffix('K') {
        (s, 1024)
    } else if let Some(s) = upper.strip_suffix("KB") {
        (s, 1024)
    } else {
        (upper.as_str(), 1)
    };

    let val: usize = num_str
        .trim()
        .parse()
        .with_context(|| format!("Límite de memoria inválido: '{}'", raw))?;
    Ok(val.saturating_mul(mult))
}

fn generate_container_id() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!("rooster-{:x}", nanos & 0xFFFF_FFFF_FFFF)
}

fn format_utc_timestamp() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();

    let days = (secs / 86_400) as i64;
    let sod = secs % 86_400;
    let hour = sod / 3_600;
    let min = (sod % 3_600) / 60;
    let sec = sod % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };

    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", y, m, d, hour, min, sec)
}

fn truncate(s: &str, max_len: usize) -> String {
    if s.chars().count() <= max_len {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_len.saturating_sub(3)).collect();
        out.push_str("...");
        out
    }
}
