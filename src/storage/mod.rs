use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, Cursor, Read};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result};
use flate2::read::GzDecoder;
use serde::{Deserialize, Serialize};
use tar::Archive;
use zip::ZipArchive;

pub fn rooster_root_dir() -> Result<PathBuf> {
    let local_app_data = std::env::var_os("LOCALAPPDATA")
        .context("La variable de entorno LOCALAPPDATA no está definida")?;
    Ok(PathBuf::from(local_app_data).join("Rooster"))
}

/// Metadatos de imagen guardados en `image.json` por `rooster build`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ImageConfig {
    pub env: BTreeMap<String, String>,
    pub workdir: Option<String>,
    pub cmd: Option<String>,
}

/// Información resumida de una imagen almacenada localmente.
#[derive(Debug, Clone)]
pub struct ImageInfo {
    pub name: String,
    pub has_config: bool,
    pub path: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContainerState {
    Created,
    Running,
    Stopped,
}

impl ContainerState {
    #[allow(dead_code)]
    pub fn as_str(&self) -> &'static str {
        match self {
            ContainerState::Created => "Created",
            ContainerState::Running => "Running",
            ContainerState::Stopped => "Stopped",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ContainerMetadata {
    pub id: String,
    pub name: String,
    pub image: String,
    pub command: String,
    pub state: ContainerState,
    pub pid: Option<u32>,
    pub appcontainer_profile: String,
    pub created_at: String,
    pub rootfs_path: String,
    #[serde(default)]
    pub volumes: Vec<String>,
}

/// Gestiona imágenes base (`.zip` / `.tar.gz`) en `C:\Rooster\images`
/// y contenedores en `C:\Rooster\containers`.
pub struct StorageManager {
    images_dir: PathBuf,
    containers_dir: PathBuf,
}

impl StorageManager {
    pub fn new() -> Result<Self> {
        let root = rooster_root_dir()?;
        let images_dir = root.join("images");
        let containers_dir = root.join("containers");

        fs::create_dir_all(&images_dir)
            .with_context(|| format!("No se pudo crear {:?}", images_dir))?;
        fs::create_dir_all(&containers_dir)
            .with_context(|| format!("No se pudo crear {:?}", containers_dir))?;

        Ok(Self {
            images_dir,
            containers_dir,
        })
    }

    pub fn image_dir(&self, name: &str) -> PathBuf {
        self.images_dir.join(sanitize_name(name))
    }

    /// Devuelve el directorio `rootfs` de una imagen (soporta tanto imágenes de `init` como de `build`).
    pub fn image_rootfs_dir(&self, name: &str) -> PathBuf {
        let base = self.image_dir(name);
        let sub = base.join("rootfs");
        if sub.is_dir() {
            sub
        } else {
            base
        }
    }

    /// Carga `image.json` si la imagen fue construida con `rooster build`.
    pub fn load_image_config(&self, name: &str) -> Result<ImageConfig> {
        let path = self.image_dir(name).join("image.json");
        if !path.is_file() {
            return Ok(ImageConfig::default());
        }
        let content = fs::read_to_string(&path)
            .with_context(|| format!("No se pudo leer {:?}", path))?;
        let cfg: ImageConfig = serde_json::from_str(&content)
            .with_context(|| format!("Error parseando {:?}", path))?;
        Ok(cfg)
    }

    /// Registra una imagen construida en `%LOCALAPPDATA%\Rooster\images\<nombre>`
    /// moviendo `build_rootfs` a `rootfs/` y guardando `image.json`.
    pub fn save_built_image(
        &self,
        name: &str,
        build_rootfs: &Path,
        config: &ImageConfig,
    ) -> Result<PathBuf> {
        let dest = self.image_dir(name);
        if dest.exists() {
            fs::remove_dir_all(&dest)
                .with_context(|| format!("No se pudo reemplazar imagen previa {:?}", dest))?;
        }
        fs::create_dir_all(&dest)?;

        let dest_rootfs = dest.join("rootfs");
        if fs::rename(build_rootfs, &dest_rootfs).is_err() {
            fs::create_dir_all(&dest_rootfs)?;
            copy_dir_recursive(build_rootfs, &dest_rootfs)?;
            let _ = fs::remove_dir_all(build_rootfs);
        }

        let config_path = dest.join("image.json");
        let json = serde_json::to_string_pretty(config)?;
        fs::write(&config_path, json)
            .with_context(|| format!("No se pudo guardar {:?}", config_path))?;

        Ok(dest)
    }

    /// Inicializa una imagen base desde una ruta local (`.zip` / `.tar.gz`) o URL HTTP(S).
    pub fn init_image(&self, name: &str, source: &str) -> Result<PathBuf> {
        let dest = self.image_dir(name);
        if dest.exists() {
            fs::remove_dir_all(&dest)
                .with_context(|| format!("No se pudo limpiar imagen previa {:?}", dest))?;
        }
        fs::create_dir_all(&dest)?;

        let is_url = source.starts_with("http://") || source.starts_with("https://");
        let lower = source.to_ascii_lowercase();

        if is_url {
            let bytes = reqwest::blocking::get(source)
                .with_context(|| format!("Error descargando imagen desde '{}'", source))?
                .error_for_status()?
                .bytes()
                .context("Error leyendo bytes de la descarga")?;

            if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
                extract_tar_gz(Cursor::new(bytes.as_ref()), &dest)?;
            } else {
                extract_zip(Cursor::new(bytes.as_ref()), &dest)?;
            }
        } else {
            let src_path = Path::new(source);
            if !src_path.exists() {
                anyhow::bail!("No se encontró el archivo de imagen '{:?}'", src_path);
            }
            if lower.ends_with(".tar.gz") || lower.ends_with(".tgz") {
                let file = File::open(src_path)?;
                extract_tar_gz(file, &dest)?;
            } else if lower.ends_with(".zip") {
                let file = File::open(src_path)?;
                extract_zip(file, &dest)?;
            } else {
                anyhow::bail!("Formato no soportado para '{}'. Usa .zip o .tar.gz", source);
            }
        }

        Ok(dest)
    }

    /// Clona el directorio de la imagen base hacia `%LOCALAPPDATA%\Rooster\containers\<id>\rootfs`.
    pub fn prepare_container_rootfs(&self, id: &str, image_name: &str) -> Result<PathBuf> {
        let image_dir = self.image_rootfs_dir(image_name);
        if !image_dir.is_dir() {
            anyhow::bail!(
                "La imagen '{}' no existe en {:?}. Ejecuta 'rooster init {} <ruta-zip-o-url>' o 'rooster build' primero.",
                image_name,
                image_dir,
                image_name
            );
        }

        let rootfs = self.containers_dir.join(id).join("rootfs");
        fs::create_dir_all(&rootfs)
            .with_context(|| format!("No se pudo crear rootfs {:?}", rootfs))?;

        copy_dir_recursive(&image_dir, &rootfs)
            .with_context(|| format!("Error clonando {:?} hacia {:?}", image_dir, rootfs))?;

        Ok(rootfs)
    }

    fn container_state_path(&self, id: &str) -> PathBuf {
        self.containers_dir.join(id).join("state.json")
    }

    pub fn save_container_metadata(&self, meta: &ContainerMetadata) -> Result<()> {
        let path = self.container_state_path(&meta.id);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(meta)?;
        fs::write(&path, json)
            .with_context(|| format!("No se pudo guardar state.json en {:?}", path))?;
        Ok(())
    }

    pub fn load_container_metadata(&self, id: &str) -> Result<ContainerMetadata> {
        let path = self.container_state_path(id);
        let content = fs::read_to_string(&path)
            .with_context(|| format!("Contenedor '{}' no encontrado", id))?;
        let meta: ContainerMetadata = serde_json::from_str(&content)?;
        Ok(meta)
    }

    pub fn update_container_state(
        &self,
        id: &str,
        state: ContainerState,
        pid: Option<u32>,
    ) -> Result<()> {
        let mut meta = self.load_container_metadata(id)?;
        meta.state = state;
        meta.pid = pid;
        self.save_container_metadata(&meta)
    }

    pub fn list_containers(&self, only_running: bool) -> Result<Vec<ContainerMetadata>> {
        let mut result = Vec::new();
        if !self.containers_dir.exists() {
            return Ok(result);
        }

        for entry in fs::read_dir(&self.containers_dir)? {
            let entry = entry?;
            let state_path = entry.path().join("state.json");
            if !state_path.is_file() {
                continue;
            }
            if let Ok(content) = fs::read_to_string(&state_path) {
                if let Ok(meta) = serde_json::from_str::<ContainerMetadata>(&content) {
                    if !only_running || meta.state == ContainerState::Running {
                        result.push(meta);
                    }
                }
            }
        }
        result.sort_by(|a, b| b.created_at.cmp(&a.created_at));
        Ok(result)
    }

    /// Monta un volumen del host (`<host_path>:<container_rel_path>`) dentro de `rootfs`
    /// creando una Junction de directorio en Windows. Devuelve `(host_abs, mount_point)`.
    pub fn mount_volume(&self, rootfs: &Path, spec: &str) -> Result<(PathBuf, PathBuf)> {
        let (host_raw, container_raw) = spec.rsplit_once(':').with_context(|| {
            format!(
                "Formato de volumen inválido '{}'. Usa <ruta-host>:<ruta-contenedor> (ej. C:\\pgdata:/data)",
                spec
            )
        })?;

        let host_path = Path::new(host_raw.trim());
        fs::create_dir_all(host_path)
            .with_context(|| format!("No se pudo crear el directorio host {:?}", host_path))?;
        let host_abs = strip_verbatim_prefix(
            fs::canonicalize(host_path)
                .with_context(|| format!("No se pudo resolver ruta host {:?}", host_path))?,
        );

        let container_rel = sanitize_archive_path(Path::new(
            container_raw.trim().trim_start_matches(['/', '\\']),
        ));
        if container_rel.as_os_str().is_empty() {
            anyhow::bail!("Ruta de destino en el contenedor vacía en '{}'", spec);
        }

        let mount_point = rootfs.join(&container_rel);
        if mount_point.exists() {
            let _ = fs::remove_dir_all(&mount_point);
        }
        if let Some(parent) = mount_point.parent() {
            fs::create_dir_all(parent)?;
        }

        let output = std::process::Command::new("cmd")
            .args([
                "/c",
                "mklink",
                "/J",
                mount_point.to_string_lossy().as_ref(),
                host_abs.to_string_lossy().as_ref(),
            ])
            .output()
            .with_context(|| format!("Error ejecutando mklink /J para {:?}", mount_point))?;

        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            anyhow::bail!(
                "No se pudo montar volumen {:?} -> {:?}: {}",
                host_abs,
                mount_point,
                stderr.trim()
            );
        }

        Ok((host_abs, mount_point))
    }

    pub fn remove_container(&self, id: &str) -> Result<()> {
        let dir = self.containers_dir.join(id);
        if !dir.exists() {
            anyhow::bail!("El contenedor '{}' no existe en {:?}", id, dir);
        }

        // Desmontar junctions primero para no tocar los datos reales del host.
        if let Ok(meta) = self.load_container_metadata(id) {
            for vol in meta.volumes {
                let p = PathBuf::from(vol);
                if p.exists() {
                    let _ = fs::remove_dir(&p);
                }
            }
        }

        fs::remove_dir_all(&dir)
            .with_context(|| format!("No se pudo eliminar el directorio {:?}", dir))?;
        Ok(())
    }

    /// Lista todas las imágenes locales en `%LOCALAPPDATA%\Rooster\images`.
    pub fn list_images(&self) -> Result<Vec<ImageInfo>> {
        let mut images = Vec::new();
        if !self.images_dir.exists() {
            return Ok(images);
        }
        for entry in fs::read_dir(&self.images_dir)? {
            let entry = entry?;
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let has_config = path.join("image.json").is_file();
            images.push(ImageInfo {
                name,
                has_config,
                path,
            });
        }
        images.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(images)
    }

    /// Elimina una imagen local de `%LOCALAPPDATA%\Rooster\images\<nombre>`.
    pub fn remove_image(&self, name: &str) -> Result<()> {
        let dir = self.image_dir(name);
        if !dir.exists() {
            anyhow::bail!("La imagen '{}' no existe en {:?}", name, dir);
        }
        fs::remove_dir_all(&dir)
            .with_context(|| format!("No se pudo eliminar la imagen {:?}", dir))?;
        Ok(())
    }
}

fn extract_tar_gz<R: Read>(reader: R, dest: &Path) -> Result<()> {
    let gz = GzDecoder::new(reader);
    let mut archive = Archive::new(gz);
    for entry_res in archive.entries()? {
        let mut entry = entry_res?;
        let rel = sanitize_archive_path(&entry.path()?);
        if rel.as_os_str().is_empty() {
            continue;
        }
        let target = dest.join(rel);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        entry.unpack(&target)?;
    }
    Ok(())
}

fn extract_zip<R: Read + io::Seek>(reader: R, dest: &Path) -> Result<()> {
    let mut archive = ZipArchive::new(reader).context("No se pudo abrir el archivo .zip")?;
    for i in 0..archive.len() {
        let mut file = archive.by_index(i)?;
        let Some(raw_path) = file.enclosed_name() else {
            continue;
        };
        let target = dest.join(raw_path);
        if file.is_dir() {
            fs::create_dir_all(&target)?;
        } else {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut out = File::create(&target)?;
            io::copy(&mut file, &mut out)?;
        }
    }
    Ok(())
}

pub fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let dst_path = dst.join(entry.file_name());
        if file_type.is_dir() {
            fs::create_dir_all(&dst_path)?;
            copy_dir_recursive(&entry.path(), &dst_path)?;
        } else if file_type.is_file() {
            fs::copy(entry.path(), &dst_path)?;
        }
    }
    Ok(())
}

fn sanitize_archive_path(path: &Path) -> PathBuf {
    let mut clean = PathBuf::new();
    for comp in path.components() {
        if let Component::Normal(seg) = comp {
            clean.push(seg);
        }
    }
    clean
}

fn strip_verbatim_prefix(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(stripped) = s.strip_prefix(r"\\?\") {
        PathBuf::from(stripped)
    } else {
        path
    }
}

fn sanitize_name(input: &str) -> String {
    input
        .chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '-' | '_' | '.' => c,
            _ => '_',
        })
        .collect()
}
