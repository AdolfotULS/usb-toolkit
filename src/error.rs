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
    #[error(
        "El archivo de {0} no coincide con el SHA256 publicado, así que no se instaló. El manifiesto puede estar atrasado respecto del fabricante; reintenta en unas horas."
    )]
    HashMismatch(String),
    #[error(
        "La copia en el USB no coincide con el original. Reintenta; si se repite, la unidad puede estar fallando."
    )]
    DamagedCopy,
    #[error(
        "No hay espacio suficiente en el USB: se necesitan {} y quedan {}. Libera espacio y reintenta.",
        size_text(*needed),
        size_text(*free)
    )]
    NoSpace { needed: u64, free: u64 },
    #[error(
        "No hay espacio suficiente en este PC para la descarga: se necesitan {} y quedan {}. Libera espacio y reintenta.",
        size_text(*needed),
        size_text(*free)
    )]
    NoLocalSpace { needed: u64, free: u64 },
    #[error(
        "El archivo pesa {} y {file_system} admite como máximo 4 GB por archivo. Usa un USB con exFAT o NTFS.",
        size_text(*size)
    )]
    FileTooLarge { size: u64, file_system: String },
    #[error(
        "Tools/{0} ya existe en el USB y no lo creó esta aplicación, así que no se modificó. Muévelo o cámbiale el nombre y reintenta."
    )]
    ForeignFile(String),
    #[error(
        "No se pudo reemplazar Tools/{0} porque está en uso. Cierra el programa si se ejecuta desde el USB y reintenta."
    )]
    FileInUse(String),
    #[error(
        "La versión anterior de {0} no está guardada en este PC. Usa el PC con el que se actualizó este USB o descárgala desde la página oficial."
    )]
    PreviousNotCached(String),
    #[error("Se retiró el USB antes de terminar. Vuelve a conectarlo y repite la operación.")]
    UsbRemoved,
    #[error("{0} no figura en el índice de programas. Actualiza el índice o desmárcalo.")]
    NotInIndex(String),
    #[error(
        "Ocurrió un error interno en la aplicación. Reintenta; si se repite, reinicia la aplicación."
    )]
    Internal,
    #[error(
        "La selección guardada estaba dañada, así que se usa la inicial. Revisa los programas marcados."
    )]
    DamagedSelection,
    #[error(
        "No se pudo leer la selección guardada: {0}. Se usa la inicial y los cambios de esta sesión no se guardarán. Cierra la aplicación y vuelve a abrirla."
    )]
    UnreadableSelection(#[source] io::Error),
    #[error("Operación cancelada.")]
    Cancelled,
}

pub fn size_text(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    let megabytes = bytes as f64 / MB;
    let text = if megabytes >= 1024.0 {
        format!("{:.1} GB", megabytes / 1024.0)
    } else {
        format!("{megabytes:.1} MB")
    };
    text.replace('.', ",")
}
