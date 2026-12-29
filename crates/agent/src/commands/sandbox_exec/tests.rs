//! Private stdin handover is bounded and never prints credentials.
use super::*;

#[test]
fn a_private_handover_reads_one_bounded_credential_or_empty_eof() {
    assert_eq!(
        room_credential(&b"invented-carrier"[..]).unwrap(),
        Some(OsString::from("invented-carrier"))
    );
    assert_eq!(room_credential(&b""[..]).unwrap(), None);
    assert_eq!(
        room_credential(&vec![b'a'; 4096][..]).unwrap(),
        Some(OsString::from("a".repeat(4096)))
    );
}

#[test]
fn a_private_handover_rejects_overflow_and_non_graphic_bytes() {
    for input in [
        vec![b'a'; 4097],
        b"secret\0value".to_vec(),
        b"secret\nvalue".to_vec(),
        "世界".as_bytes().to_vec(),
    ] {
        assert!(matches!(
            room_credential(input.as_slice()),
            Err(SandboxExecError::CredentialFormat)
        ));
    }
}

#[test]
fn a_private_handover_preserves_the_io_failure_without_secret_text() {
    struct Broken;
    impl std::io::Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::from(io::ErrorKind::BrokenPipe))
        }
    }
    let result = room_credential(Broken);
    assert!(
        matches!(result, Err(SandboxExecError::CredentialRead(source)) if source.kind() == io::ErrorKind::BrokenPipe)
    );
}
