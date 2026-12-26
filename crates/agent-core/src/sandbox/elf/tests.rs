//! Synthetic ELF headers avoid executing or consulting any host program.
use super::*;
fn elf(wide: bool, little: bool, interpreter: &[u8]) -> Vec<u8> {
    let (header, entry) = if wide { (64, 56) } else { (52, 32) };
    let mut bytes = vec![0; header + entry];
    bytes[..7].copy_from_slice(&[
        0x7f,
        b'E',
        b'L',
        b'F',
        if wide { 2 } else { 1 },
        if little { 1 } else { 2 },
        1,
    ]);
    let mut word = |offset, size, number: u64| {
        let encoded = if little {
            number.to_le_bytes()
        } else {
            number.to_be_bytes()
        };
        let source = if little { &encoded[..size] } else { &encoded[8 - size..] };
        bytes[offset..offset + size].copy_from_slice(source);
    };
    if wide {
        word(32, 8, 64);
        word(54, 2, 56);
        word(56, 2, 1);
        word(header + 8, 8, 120);
        word(header + 32, 8, interpreter.len().try_into().unwrap());
    } else {
        word(28, 4, 52);
        word(42, 2, 32);
        word(44, 2, 1);
        word(header + 4, 4, 84);
        word(header + 16, 4, interpreter.len().try_into().unwrap());
    }
    word(header, 4, 3);
    bytes.extend_from_slice(interpreter);
    bytes
}
#[test]
fn discovers_elf32_and_elf64_interpreters_in_either_byte_order() {
    for wide in [false, true] {
        for little in [false, true] {
            assert_eq!(
                elf_interpreter(&elf(wide, little, "/lib/żółw\0".as_bytes())).unwrap(),
                Some("/lib/żółw")
            );
        }
    }
}
#[test]
fn non_elf_and_static_elf_have_no_interpreter() {
    for bytes in [b"".as_slice(), b"#!/bin/sh\n", b"ordinary data"] {
        assert_eq!(elf_interpreter(bytes).unwrap(), None);
    }
    let mut bytes = elf(true, true, b"/loader\0");
    bytes[64..68].fill(0);
    assert_eq!(elf_interpreter(&bytes).unwrap(), None);
}
#[test]
fn malformed_elf_ranges_and_interpreters_are_refused() {
    let valid = elf(true, true, b"/loader\0");
    for end in [4, 7, 63, 64, 119, valid.len() - 1] {
        assert!(matches!(
            elf_interpreter(&valid[..end]),
            Err(ElfInterpreterError::Header)
        ));
    }
    for interpreter in [b"/loader".as_slice(), b"\0", b"/a\0b\0"] {
        assert!(matches!(
            elf_interpreter(&elf(true, true, interpreter)),
            Err(ElfInterpreterError::Header)
        ));
    }
    assert!(matches!(
        elf_interpreter(&elf(true, true, b"/bad\xff\0")),
        Err(ElfInterpreterError::Interpreter(_))
    ));
    for (offset, value) in [(4, 3), (5, 0), (6, 2), (54, 1)] {
        let mut bytes = valid.clone();
        bytes[offset] = value;
        assert!(matches!(elf_interpreter(&bytes), Err(ElfInterpreterError::Header)));
    }
    let mut bytes = valid;
    bytes[32..40].fill(255);
    assert!(matches!(elf_interpreter(&bytes), Err(ElfInterpreterError::Header)));
}
