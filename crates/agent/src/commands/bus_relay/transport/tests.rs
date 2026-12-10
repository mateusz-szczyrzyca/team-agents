use super::*;
use std::io::Read;

#[test]
fn shared_stream_description_restores_original_flags() {
    let (input, peer) = UnixStream::pair().unwrap();
    let output = input.try_clone().unwrap();
    drop(peer);
    let (bus, _bus_peer) = UnixStream::pair().unwrap();
    let original = fcntl_getfl(&input).unwrap();

    relay_streams(input.as_fd(), output.as_fd(), &bus).unwrap();

    assert_eq!(fcntl_getfl(&input).unwrap(), original);
}

#[test]
fn input_eof_drains_already_buffered_bus_responses() {
    let (input, input_peer) = UnixStream::pair().unwrap();
    drop(input_peer);
    let (output, mut output_peer) = UnixStream::pair().unwrap();
    let (bus, _bus_peer) = UnixStream::pair().unwrap();
    let expected = b"queued bus response";
    let pending = Pending {
        requests: Vec::new(),
        responses: expected.to_vec(),
    };

    transfer(input.as_fd(), output.as_fd(), &bus, pending).unwrap();
    drop(output);
    let mut actual = Vec::new();
    output_peer.read_to_end(&mut actual).unwrap();

    assert_eq!(actual, expected);
}
