use clap::{Parser, Subcommand};

/// Rooster: Motor de contenedores ligero y 100% nativo para Windows (Job Objects + AppContainer).
#[derive(Debug, Parser)]
#[command(name = "rooster", version, about, long_about = None)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Commands,
}

#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Inicializa una imagen base desde un archivo .zip / .tar.gz local o una URL.
    Init {
        /// Nombre de la imagen local (ej. alpine-win, busybox)
        name: String,

        /// Ruta local (.zip / .tar.gz) o URL HTTP(S)
        source: String,
    },

    /// Construye una imagen a partir de un Roosterfile en el directorio de contexto.
    Build {
        /// Nombre de la imagen resultante (-t)
        #[arg(short = 't', long = "tag")]
        tag: String,

        /// Directorio de contexto que contiene el Roosterfile
        #[arg(default_value = ".")]
        context: String,
    },

    /// Ejecuta un comando aislado en un Job Object y AppContainer.
    Run {
        /// Límite máximo de memoria RAM (ej. 256M, 1G)
        #[arg(long)]
        mem: Option<String>,

        /// Límite de tasa de CPU en porcentaje (1-100)
        #[arg(long)]
        cpu: Option<u32>,

        /// Habilita red completa de cliente y servidor (puertos entrantes/salientes)
        #[arg(long)]
        net: bool,

        /// Monta un volumen persistente del host (<ruta-host>:<ruta-contenedor>)
        #[arg(short = 'v', long = "volume")]
        volumes: Vec<String>,

        /// Nombre opcional para el contenedor
        #[arg(long)]
        name: Option<String>,

        /// Nombre de la imagen inicializada con 'rooster init'
        image: String,

        /// Comando y argumentos a ejecutar dentro del contenedor (opcional si la imagen define CMD)
        #[arg(num_args = 0.., trailing_var_arg = true)]
        command: Vec<String>,
    },

    /// Lista los contenedores activos y detenidos.
    Ps {
        /// Mostrar únicamente contenedores en ejecución
        #[arg(short, long)]
        running: bool,
    },

    /// Detiene un contenedor en ejecución.
    Stop {
        /// Identificador del contenedor
        id: String,
    },

    /// Elimina un contenedor detenido, su perfil AppContainer y su rootfs.
    Rm {
        /// Identificador del contenedor
        id: String,
    },

    /// Lista las imágenes locales almacenadas.
    Images,

    /// Elimina una imagen local.
    Rmi {
        /// Nombre de la imagen a eliminar
        name: String,
    },
}
