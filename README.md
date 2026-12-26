# Rooster

Motor de contenedores ligero y **100% nativo para Windows** (compatible con **Windows Home y Pro**, sin WSL2 ni `vmcompute`/HCS) construido sobre primitivas del kernel de Windows NT:

- **Job Objects** (`Rooster_Job_<id>`): `CreateJobObjectW`, `SetInformationJobObject` (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`, memoria y CPU), `QueryInformationJobObject` y `TerminateJobObject`.
- **AppContainer + ACLs** (`Rooster.Container.<id>`): `CreateAppContainerProfile`, `SetEntriesInAclW`, `SetNamedSecurityInfoW` y `DeleteAppContainerProfile` sobre `%LOCALAPPDATA%\Rooster\containers\<id>\rootfs`.

## Compilación

```powershell
cargo build --release
```

El binario se genera en `.\target\x86_64-pc-windows-msvc\release\rooster.exe`.

---

## Pruebas rápidas en Windows Home

### Opción A: Python Embeddable Package (`.zip`)

```powershell
# 1. Descargar e inicializar Python 3.12 Embeddable como imagen 'py312'
.\target\x86_64-pc-windows-msvc\release\rooster.exe init py312 https://www.python.org/ftp/python/3.12.8/python-3.12.8-embed-amd64.zip

# 2. Ejecutar un script Python aislado con límite de 128 MB de RAM y 25% de CPU (sin acceso a red)
.\target\x86_64-pc-windows-msvc\release\rooster.exe run --mem 128M --cpu 25 py312 python.exe -c "import os; print('Hola desde Rooster en', os.getcwd())"
```

### Opción B: BusyBox para Windows (`busybox.exe`)

```powershell
# 1. Empaquetar busybox.exe en un .zip local e inicializar la imagen 'busybox'
New-Item -ItemType Directory -Force -Path .\tmp_busybox | Out-Null
Invoke-WebRequest -Uri "https://frippery.org/files/busybox/busybox64.exe" -OutFile .\tmp_busybox\busybox.exe
Compress-Archive -Path .\tmp_busybox\busybox.exe -DestinationPath .\busybox.zip -Force
.\target\x86_64-pc-windows-msvc\release\rooster.exe init busybox .\busybox.zip

# 2. Ejecutar un comando rápido
.\target\x86_64-pc-windows-msvc\release\rooster.exe run --mem 64M --cpu 20 busybox busybox.exe ls -la

# 3. Iniciar una sesión interactiva de shell
.\target\x86_64-pc-windows-msvc\release\rooster.exe run --mem 256M --cpu 50 busybox busybox.exe sh
```

---

## Automatización con `Roosterfile` (`rooster build`)

Crea un archivo `app.py` y un `Roosterfile` en tu directorio de proyecto usando la imagen base `py312` (Python Embeddable):

**`app.py`**
```python
import os
print("Ejecutando app en entorno:", os.environ.get("APP_ENV", "dev"))
print("Directorio actual:", os.getcwd())
```

**`Roosterfile`**
```text
FROM py312
WORKDIR /app
COPY app.py .
ENV APP_ENV=production
CMD python.exe app.py
```

Construye y ejecuta la imagen sin necesidad de repetir el comando:

```powershell
# 1. Construir la imagen 'mi-app' desde el directorio actual
.\target\x86_64-pc-windows-msvc\release\rooster.exe build -t mi-app .

# 2. Ejecutar 'mi-app' usando automáticamente WORKDIR, ENV y CMD de image.json
.\target\x86_64-pc-windows-msvc\release\rooster.exe run --mem 128M --cpu 25 mi-app
```

---

## Bases de datos y volúmenes persistentes (ej. PostgreSQL)

Con `--net` (habilita capacidades de cliente/servidor TCP y exención de loopback) y `-v <host>:<contenedor>` (monta una carpeta persistente del host mediante NTFS Junction con permisos ACL):

```powershell
# 1. Importar los binarios portables de PostgreSQL para Windows (.zip)
rooster init pg16 .\postgresql-16-windows-x64-binaries.zip

# 2. Inicializar la base de datos en un volumen persistente C:\pgdata
rooster run --mem 512M --cpu 50 -v C:\pgdata:/pgdata pg16 pgsql\bin\initdb.exe -D pgdata -U postgres --auth=trust

# 3. Levantar el servidor escuchando en el puerto 5432
rooster run --mem 512M --cpu 50 --net -v C:\pgdata:/pgdata pg16 pgsql\bin\postgres.exe -D pgdata -h 0.0.0.0 -p 5432
```

### Automatizar PostgreSQL con un `Roosterfile`

**`Roosterfile`**
```text
FROM pg16
ENV POSTGRES_USER=postgres
RUN pgsql\bin\initdb.exe -D pgdata -U postgres --auth=trust
CMD pgsql\bin\postgres.exe -D pgdata -h 0.0.0.0 -p 5432
```

```powershell
# Construir imagen personalizada de PostgreSQL ya inicializada
rooster build -t mi-postgres .

# Ejecutarla (con --net para escuchar en el puerto 5432 y -v opcional si deseas persistir datos externos)
rooster run --mem 512M --cpu 50 --net mi-postgres
```

---

## Gestión del ciclo de vida

```powershell
# Listar contenedores (estado en tiempo real y memoria pico desde Job Objects)
.\target\x86_64-pc-windows-msvc\release\rooster.exe ps

# Detener instantáneamente todos los procesos de un contenedor (TerminateJobObject)
.\target\x86_64-pc-windows-msvc\release\rooster.exe stop <container_id>

# Detener (si sigue activo), revocar perfil AppContainer y eliminar rootfs
.\target\x86_64-pc-windows-msvc\release\rooster.exe rm <container_id>
```

## Estructura en disco

- **Imágenes base**: `%LOCALAPPDATA%\Rooster\images\<nombre>\`
- **Contenedores (`rootfs` y `state.json`)**: `%LOCALAPPDATA%\Rooster\containers\<id>\`
