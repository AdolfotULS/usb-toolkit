# usb-toolkit

Aplicación de escritorio para Windows que llena y actualiza pendrives de mantenimiento. Descarga cada programa desde su fabricante, verifica su SHA256 y lo copia al USB sin ejecutarlo.

Está en desarrollo: la primera etapa se construye por issues y pull requests.

## Compilación

Requiere Windows 10 u 11 y Rust estable con el toolchain MSVC.

```powershell
cargo build --release
```

El ejecutable queda en `target\release\usb-toolkit.exe`.
