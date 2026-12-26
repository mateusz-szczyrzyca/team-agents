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
/// Reads `PT_INTERP` from an ELF32 or ELF64 prefix in either byte order.
/// Non-ELF programs and static ELF programs have no interpreter.
///
/// # Errors
/// Returns [`ElfInterpreterError::Header`] for malformed or truncated ELF data,
/// or [`ElfInterpreterError::Interpreter`] for a non-UTF-8 interpreter path.
pub fn elf_interpreter(bytes: &[u8]) -> Result<Option<&str>, ElfInterpreterError> {
    if bytes.get(..4) != Some(b"\x7fELF") {
        return Ok(None);
    }
    let wide = match bytes.get(4) {
        Some(1) => false,
        Some(2) => true,
        _ => return Err(ElfInterpreterError::Header),
    };
    let order = match bytes.get(5) {
        Some(1) => Order::Little,
        Some(2) => Order::Big,
        _ => return Err(ElfInterpreterError::Header),
    };
    if bytes.get(6) != Some(&1) {
        return Err(ElfInterpreterError::Header);
    }
    let (header, offset_at, width, size_at, count_at, minimum) = if wide {
        (64, 32, 8, 54, 56, 56)
    } else {
        (52, 28, 4, 42, 44, 32)
    };
    bytes.get(..header).ok_or(ElfInterpreterError::Header)?;
    let offset = number(bytes, offset_at, width, order)?;
    let size = number(bytes, size_at, 2, order)?;
    let count = number(bytes, count_at, 2, order)?;
    if count == 0 {
        return Ok(None);
    }
    if size < minimum || count == 65535 {
        return Err(ElfInterpreterError::Header);
    }
    let length = size.checked_mul(count).ok_or(ElfInterpreterError::Header)?;
    let end = offset.checked_add(length).ok_or(ElfInterpreterError::Header)?;
    bytes.get(offset..end).ok_or(ElfInterpreterError::Header)?;
    for i in 0..count {
        let start = offset
            .checked_add(i.checked_mul(size).ok_or(ElfInterpreterError::Header)?)
            .ok_or(ElfInterpreterError::Header)?;
        let end = start.checked_add(size).ok_or(ElfInterpreterError::Header)?;
        let entry = bytes.get(start..end).ok_or(ElfInterpreterError::Header)?;
        if number(entry, 0, 4, order)? != 3 {
            continue;
        }
        let (file_at, length_at) = if wide { (8, 32) } else { (4, 16) };
        let start = number(entry, file_at, width, order)?;
        let length = number(entry, length_at, width, order)?;
        let end = start.checked_add(length).ok_or(ElfInterpreterError::Header)?;
        let raw = bytes
            .get(start..end)
            .and_then(|value| value.strip_suffix(&[0]))
            .ok_or(ElfInterpreterError::Header)?;
        if raw.is_empty() || raw.contains(&0) {
            return Err(ElfInterpreterError::Header);
        }
        return std::str::from_utf8(raw)
            .map(Some)
            .map_err(ElfInterpreterError::Interpreter);
    }
    Ok(None)
}
/// Byte order encoded in the ELF identification bytes.
#[derive(Debug, Clone, Copy)]
enum Order {
    /// Least significant byte first.
    Little,
    /// Most significant byte first.
    Big,
}
/// Reads a bounded unsigned integer without indexing or host-endian assumptions.
fn number(bytes: &[u8], offset: usize, width: usize, order: Order) -> Result<usize, ElfInterpreterError> {
    let end = offset.checked_add(width).ok_or(ElfInterpreterError::Header)?;
    let raw = bytes.get(offset..end).ok_or(ElfInterpreterError::Header)?;
    let append = |value: usize, byte: &u8| {
        value
            .checked_mul(256)
            .and_then(|value| value.checked_add(usize::from(*byte)))
            .ok_or(ElfInterpreterError::Header)
    };
    match order {
        Order::Little => raw.iter().rev().try_fold(0, append),
        Order::Big => raw.iter().try_fold(0, append),
    }
}

#[cfg(test)]
mod tests;
