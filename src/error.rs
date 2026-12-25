use std::io;

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("No se pudo conectar con {host}: {detail}. Revisa la conexión a internet y reintenta.")]
    Network { host: String, detail: String },
    #[error(
        "{host} respondió con el código {status}. El archivo puede haber sido retirado o el fabricante puede bloquear las descargas automáticas. Reintenta más tarde o descárgalo desde su página oficial."
    )]
    HttpStatus { host: String, status: u16 },
    #[error(
        "Se rechazó una dirección sin HTTPS ({0}). No se descargó nada; elige otro programa o descárgalo desde su página oficial."
    )]
    InsecureUrl(String),
    #[error("{host} superó el tamaño esperado para este archivo. Reintenta más tarde.")]
    ResponseTooLarge { host: String },
    #[error("La descarga desde {host} se cortó antes de terminar. Revisa la conexión y reintenta.")]
    IncompleteDownload { host: String },
    #[error(
        "El índice de programas no es válido ({0}). Pulsa «Actualizar índice» para volver a descargarlo."
    )]
    InvalidIndex(String),
    #[error(
        "Todavía no hay un índice de programas guardado. Conéctate a internet y pulsa «Actualizar índice»."
    )]
    MissingIndex,
    #[error("El manifiesto de {id} no es válido ({detail}). Reintenta más tarde.")]
    InvalidManifest { id: String, detail: String },
    #[error(
        "{0} no ofrece un instalador compatible con Windows de 64 bits. Descárgalo desde su página oficial."
    )]
    NoCompatibleInstaller(String),
    #[error(
        "No se pudo usar la carpeta de datos de este PC: {0}. Revisa los permisos y el espacio libre."
    )]
    LocalIo(#[source] io::Error),
    #[error(
        "No se pudo leer o escribir en el USB: {0}. Comprueba que siga conectado y que no esté protegido contra escritura."
    )]
    UsbIo(#[source] io::Error),
    #[error(
        "El registro del USB (Tools\\.toolkit\\state.json) está dañado: {0}. Pulsa «Reconstruir registro» para guardar una copia y empezar uno nuevo; los programas del USB no se borran."
    )]
    DamagedState(String),
    #[error(
        "La carpeta {0} del USB es un enlace a otra ubicación. Por seguridad no se escribirá en ella; reemplázala por una carpeta normal."
    )]
    LinkedFolder(String),
    #[error("Operación cancelada.")]
    Cancelled,
}
