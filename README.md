# usb-toolkit

Aplicación de escritorio para Windows que llena y actualiza pendrives de mantenimiento. Eliges un USB, marcas programas y la app los descarga desde el fabricante, verifica su SHA256 y los copia sin ejecutarlos ni extraerlos.

No necesita servidor, cuenta ni permisos de administrador. Consulta por sí misma el índice público de winget para saber cuál es la última versión de cada programa. La interfaz está en inglés.

## Uso

1. Conecta el USB y elígelo arriba. Solo aparecen unidades conectadas por USB, incluidos los SSD externos; el disco del sistema nunca se ofrece.
2. Marca los programas que quieras. Con **Add program** puedes buscar cualquier otro del índice; la selección queda guardada en el PC.
3. Pulsa **Apply selection** para copiar los que faltan y reparar los modificados.
4. Pulsa **Update all** para actualizar los programas desactualizados del USB.

| Estado | Significado |
| --- | --- |
| Not installed | No está en el USB |
| Up to date | Coincide con la última versión del índice |
| Outdated | Hay una versión más nueva |
| Modified | El archivo falta, no se puede leer o cambió desde que se copió |
| Error | La última operación falló; debajo se explica por qué y qué hacer |

**Restore** restaura la versión anterior si está guardada en ese PC. **Apply selection** no la vuelve a actualizar, pero **Update all** sí.

Desmarcar un programa no lo borra del USB.

## Qué guarda y dónde

| Lugar | Contenido |
| --- | --- |
| `<USB>\Tools\Diagnostics`, `Drivers`, `Essentials`, `Custom` | Los archivos tal como los entrega el fabricante |
| `<USB>\Tools\.toolkit\state.json` | Versión, ruta y SHA256 de cada programa |
| `%LOCALAPPDATA%\usb-toolkit` | Índice, selección y caché con las versiones anteriores |

La app no toca nada fuera de `Tools\` ni archivos que no figuren en su registro. Si retiras el USB durante una copia, queda completa la versión anterior o la nueva, y la operación se termina o se descarta al volver a conectarlo. Si quedaron programas sin copiar o actualizar, al reconectar el mismo USB aparece **Resume** para continuar solo con ellos; la app no sigue por su cuenta y lo olvida si la cierras.

La caché conserva hasta tres versiones por programa. Se puede borrar con la app cerrada, pero entonces no se podrá volver a las versiones anteriores.

## Límites

- Algunos fabricantes bloquean las descargas automáticas. TechPowerUp responde con un error 404 a esta app, así que GPU-Z se obtiene del paquete de Chocolatey y NVCleanstall de SourceForge. No son fuentes oficiales: solo se acepta el archivo si su SHA256 es el que publica winget para el del fabricante. Pueden tardar en publicar una versión nueva; mientras tanto se conserva la que ya está en el USB.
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

La prueba de red valida el índice y los manifiestos de todos los programas iniciales:

```powershell
cargo test --test network -- --ignored
```

## Próximas etapas

- **Etapa 2:** AMD Adrenalin, importación asistida de Intel RST, carpeta local y herramientas propias publicadas en Releases.
- **Etapa 3:** autoactualización de la app y actualización opcional de Ventoy.

## Licencia

El código de usb-toolkit se publica bajo la [licencia MIT](LICENSE). Los programas que descarga conservan la licencia de su fabricante.
