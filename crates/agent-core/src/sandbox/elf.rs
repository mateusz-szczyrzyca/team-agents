//! Bounded inspection of an ELF program's dynamic interpreter.
/// Why ELF interpreter discovery failed.
#[derive(Debug, thiserror::Error)]
pub enum ElfInterpreterError {
    /// A header, table or interpreter range is malformed or outside the supplied bytes.
    #[error("invalid or truncated ELF interpreter header")]
    Header,
    /// The interpreter path is not UTF-8.
    #[error("invalid ELF interpreter path")]
    Interpreter(#[source] std::str::Utf8Error),
}
/// Reads PT_INTERP from an ELF32 or ELF64 prefix in either byte order.
/// Non-ELF programs and static ELF programs have no interpreter.
///
/// # Errors
/// Returns [`ElfInterpreterError::Header`] for malformed or truncated ELF data,
/// or [`ElfInterpreterError::Interpreter`] for a non-UTF-8 interpreter path.
pub fn elf_interpreter(bytes: &[u8]) -> Result<Option<&str>, ElfInterpreterError> {
    let _bytes = bytes;
    Ok(None)
}

#[cfg(test)]
mod tests;
