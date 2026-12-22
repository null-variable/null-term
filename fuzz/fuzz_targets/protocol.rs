//! Bytes from a peer never crash the reader, and what it accepts survives another trip.
#![no_main]

use libfuzzer_sys::fuzz_target;
use mux_protocol::{Envelope, read_message, write_message};

fn encode(message: &Envelope) -> Vec<u8> {
    let mut bytes = Vec::new();
    write_message(&mut bytes, message).unwrap();
    bytes
}

fuzz_target!(|body: &[u8]| {
    let mut bytes = (body.len() as u32).to_le_bytes().to_vec();
    bytes.extend_from_slice(body);
    if let Ok(message) = read_message(&mut bytes.as_slice()) {
        // Compared as bytes, because a ratio may be NaN.
        let sent = encode(&message);
        let received = read_message(&mut sent.as_slice()).unwrap();
        assert_eq!(encode(&received), sent);
    }
});
