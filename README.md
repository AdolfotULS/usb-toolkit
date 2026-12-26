# usb-toolkit

Aplicación de escritorio para Windows que llena y actualiza pendrives de mantenimiento. Eliges un USB, marcas programas y la app los descarga del fabricante, verifica su SHA256 y los copia sin ejecutarlos. La única excepción es el instalador de Intel RST, que se ejecuta para extraer sus drivers si lo confirmas.

No necesita servidor, cuenta ni permisos de administrador. Consulta por sí misma el índice público de winget para saber cuál es la última versión de cada programa. La interfaz está en inglés.

## Uso

1. Conecta el USB y elígelo arriba. Solo aparecen unidades conectadas por USB, incluidos los SSD externos; el disco del sistema nunca se ofrece.
2. Marca los programas que quieras. Con **Add program** puedes buscar cualquier otro del índice; la selección queda guardada en el PC.
3. Pulsa **Apply selection** para copiar los que faltan y reparar los modificados.
4. Pulsa **Update all** para actualizar los programas desactualizados del USB.

### Versiones portables

Los programas con versión portable tienen casillas propias, que empiezan desmarcadas. Puedes combinarlas entre sí y con el instalador:

- **(portable, ZIP)**: el archivo comprimido tal como lo publica el fabricante. Hay que extraerlo en el PC.
- **(portable, folder)**: ya extraído en su carpeta, por ejemplo `Tools\Diagnostics\CPU-Z portable`. Se ejecuta directamente desde el USB.

| Programa | Portable |
| --- | --- |
| CPU-Z, HWiNFO, SumatraPDF, VLC | ZIP o carpeta |
| Display Driver Uninstaller | EXE que se extrae a una carpeta |
| GPU-Z, NVCleanstall | El archivo normal ya se puede ejecutar sin instalar |

Al actualizar una carpeta, la app solo cambia los archivos que copió ella. Los que añadas tú y la configuración del programa (`.ini`) se conservan. Restaurar la versión anterior de una carpeta necesita su ZIP en la caché del PC: si la copiaste desde otro PC, no se podrá restaurar. VLC tiene casi 600 archivos, así que su carpeta tarda más en copiarse que el ZIP.

### Archivos y carpetas propias

Con **File…** o **Folder…** agregas un archivo o una carpeta de tu PC. Se copia en `Tools\Custom\<nombre>` y **Update all** la mantiene al día:

- Los cambios se detectan por contenido y solo se copian los archivos que cambiaron. Si editas el original con la app abierta, pulsa **Check again**.
- Si borras un archivo del original, se borra también del USB, salvo que lo hayas modificado allí. Los archivos que añadas a la carpeta del USB se conservan.
- Si cambias la copia del USB, aparece **Modified** y la app pregunta antes de reemplazarla.
- Los `.ini` se actualizan como cualquier otro archivo.
- Si el original no está disponible, la copia del USB se conserva.
- No se admiten enlaces ni un original que esté en el mismo USB. Las carpetas vacías no se copian.

La ruta del original se guarda solo en el PC. La versión que se muestra es la fecha del archivo más reciente. Cada versión guardada ocupa en la caché del PC lo mismo que la carpeta. Si dos PC tienen una herramienta con el mismo nombre, para la app es la misma: cada uno copia su contenido.

### Herramientas de GitHub

En **Add from GitHub** escribe `owner/repo` o pega la dirección del repositorio. La app copia su última versión estable en `Tools\Custom`:

- Solo admite repositorios públicos que publiquen Releases.
- Si la versión trae varios archivos, elige uno en su fila. La app recuerda la elección aunque el nombre incluya la versión. Si ningún archivo nuevo coincide con ella, te pide elegir otra vez en lugar de adivinar.
- Un ZIP se puede copiar tal cual o marcar **Extract** para extraerlo en su propia carpeta. Los `.ini` de esa carpeta se conservan al actualizar.
- Si GitHub no publica el SHA256 del archivo, no se instala.
- GitHub admite 60 consultas por hora sin cuenta. Al alcanzar el límite, la app usa el último dato e indica desde qué hora puedes reintentar.

### Drivers Intel RST

Sirven para **Cargar controlador** cuando el instalador de Windows no muestra el disco. Intel rechaza las descargas de esta app, así que el archivo lo descargas tú:

1. En **Drivers**, pulsa **Open Intel download page** y descarga `SetupRST.exe`.
2. Pulsa **Import SetupRST.exe…** y elige uno o varios. La app solo acepta instaladores de Intel RST con una firma válida de Intel, y la versión de cada rama es la de los drivers extraídos.
3. Pulsa **Extract drivers**. La app ejecuta el instalador de Intel solo para extraer los drivers en una carpeta temporal del PC, y Windows pedirá permisos de administrador. No se instala nada.
4. Marca las ramas que quieras y pulsa **Apply selection**.

Cada rama (17, 18, 19, 20, 21…) es un programa independiente, con su propia vuelta atrás. Importar la 20.4 reemplaza a la 20.2 y no toca la 19.5. Lo importado queda en la caché del PC, así que sirve para otros pendrives y no necesita un USB conectado.

| Rama | Equipos |
| --- | --- |
| 17.x | Chipsets de las series 100, 200 y 300 |
| 18.x | 11.ª generación y algunos equipos de 10.ª |
| 19.x | 11.ª a 13.ª generación (19.2, solo hasta la 12.ª) |
| 20.x | 12.ª a 15.ª generación |
| 21.x | Core Ultra Serie 3, sin confirmar por Intel |

En el instalador de Windows elige la carpeta de la rama en `Tools\Drivers\Intel RST` y dentro de ella `VMD` si el equipo tiene VMD activo en la BIOS, o `Non-VMD` si no.

La app no puede saber si Intel publicó otra versión. Por eso estos drivers aparecen como **Last imported** y nunca como **Up to date**.

| Estado | Significado |
| --- | --- |
| Not installed | No está en el USB |
| Up to date | Coincide con la última versión del índice |
| Last imported | Es la última versión de Intel RST que importaste; puede haber otra más nueva |
| Newer | El USB tiene un Intel RST más nuevo que el que importaste en este PC, y se conserva |
| Outdated | Hay una versión más nueva |
| Unknown | El archivo está intacto, pero no se sabe cuál es la última versión; actualiza el índice o comprueba que el original esté disponible |
| Modified | El archivo falta, no se puede leer o cambió desde que se copió |
| Error | La última operación falló; debajo se explica por qué y qué hacer |

**Restore** restaura la versión anterior si está guardada en ese PC. **Apply selection** no la vuelve a actualizar, pero **Update all** sí.

Desmarcar un programa no lo borra del USB.

## Qué guarda y dónde

| Lugar | Contenido |
| --- | --- |
| `<USB>\Tools\Diagnostics`, `Drivers`, `Essentials`, `Custom` | Los archivos tal como los entrega el fabricante |
| `<USB>\Tools\.toolkit\state.json` | Versión, ruta y SHA256 de cada programa |
| `%LOCALAPPDATA%\usb-toolkit` | Índice, selección, rutas de las herramientas propias y caché con las versiones anteriores |

La app no toca nada fuera de `Tools\` ni archivos que no figuren en su registro. Si retiras el USB durante una copia, queda completa la versión anterior o la nueva, y la operación se termina o se descarta al volver a conectarlo. Si quedaron programas sin copiar o actualizar, al reconectar el mismo USB aparece **Resume** para continuar solo con ellos; la app no sigue por su cuenta y lo olvida si la cierras.

La caché conserva hasta tres versiones por programa. Se puede borrar con la app cerrada, pero entonces no se podrá volver a las versiones anteriores.

## De dónde salen los datos

La versión y el SHA256 vienen de un catálogo público y no del servidor que entrega el archivo, salvo en las herramientas de GitHub:

| Programas | Catálogo |
| --- | --- |
| La mayoría, y las portables de SumatraPDF y VLC | winget |
| Portables de CPU-Z, HWiNFO y Display Driver Uninstaller | Scoop (Extras) |
| AMD Adrenalin | Chocolatey |
| Las que agregas desde GitHub | GitHub Releases |
| Intel RST | Ninguno: se comprueba la firma de Intel en el archivo que descargas |

En las herramientas de GitHub, el archivo y su SHA256 vienen del mismo sitio. La verificación detecta una descarga dañada, pero no un archivo publicado por alguien que tomó control de la cuenta. Agrega solo repositorios en los que confíes.

La dirección de descarga también la indica el catálogo. Suele ser la del fabricante; HWiNFO, por ejemplo, se descarga de `sac.sk`.

## Límites

- Algunos fabricantes bloquean las descargas automáticas. TechPowerUp responde con un error 404 a esta app, así que GPU-Z se obtiene del paquete de Chocolatey y NVCleanstall de SourceForge. No son fuentes oficiales: solo se acepta el archivo si su SHA256 es el que publica winget para el del fabricante. Pueden tardar en publicar una versión nueva; mientras tanto se conserva la que ya está en el USB.
- AMD tampoco permite la descarga directa. El instalador de Adrenalin se obtiene de una copia no oficial en GitHub y solo se acepta si su SHA256 es el que publica Chocolatey. Ocupa unos 1,7 GB por versión, también en la caché del PC, y es el paquete para Windows 11.
- CrystalDiskInfo no tiene casilla portable porque ningún catálogo consultado publica su SHA256.
- El índice y los manifiestos los mantiene la comunidad de winget y pueden atrasarse. Si el archivo del fabricante ya cambió, el SHA256 no coincide y no se instala.
- Se elige el instalador de 64 bits en inglés; si no existe, el neutro. Solo se usa otro idioma cuando el fabricante no ofrece ninguno de los dos. Un programa ya copiado en otro idioma cambia a inglés cuando sale su próxima versión.
- FAT32 no admite archivos de más de 4 GB. Usa exFAT o NTFS si los necesitas.
- Durante una actualización el USB necesita espacio para la versión nueva y la antigua a la vez.
- La licencia de cada programa es responsabilidad de quien lo usa. HWiNFO exige una licencia Pro para uso comercial.
- Ventoy es opcional: la app funciona con cualquier pendrive y nunca lo instala ni formatea.

## Compilación

Requiere Windows 10 u 11 de 64 bits y Rust estable con el toolchain MSVC.

```powershell
cargo build --release
```

El ejecutable queda en `target\release\usb-toolkit.exe`.

## Pruebas

No hay integración continua; el pipeline se ejecuta en local antes de cada PR:

```powershell
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --release
```

Las pruebas de red validan los catálogos de todos los programas iniciales, una release de GitHub y las fuentes alternativas, salvo la descarga completa de AMD:

```powershell
cargo test --test network -- --ignored
```

La prueba con instaladores reales de Intel usa los `SetupRST.exe` de la carpeta que indiques, y Windows pide permiso de administrador por cada uno:

```powershell
$env:RST_SETUPS = 'C:\ruta\con\instaladores'
cargo test --test rst extracts_the_real_setups -- --ignored
```

La de drivers ya extraídos solo lee la carpeta indicada, con una subcarpeta por versión:

```powershell
$env:RST_DRIVERS = 'C:\ruta\con\drivers'
cargo test --test rst reads_the_real_drivers -- --ignored
```

## Próximas etapas

- **Etapa 3:** autoactualización de la app y actualización opcional de Ventoy.

## Licencia

El código de usb-toolkit se publica bajo la [licencia MIT](LICENSE). Los programas que descarga conservan la licencia de su fabricante.
