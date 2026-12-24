use crate::Stream;
use mux_protocol::{ClientRole, Envelope, PROTOCOL, Request, read_message, write_message};
use std::{io, path::Path};

/// Connects as the pane that `token` belongs to. The stream then carries lines of MCP messages.
pub fn open_mcp(path: &Path, token: String) -> io::Result<Stream> {
    let stream = crate::connect(path)?;
    let hello = Request::Hello {
        protocol: PROTOCOL,
        app_version: env!("CARGO_PKG_VERSION").into(),
        role: ClientRole::McpBridge,
    };
    for (id, body) in [(1, hello), (2, Request::OpenMcp { token })] {
        write_message(&mut &stream, &Envelope::Request { id, body })?;
        // Not buffered, as that could take some of what follows.
        match read_message(&mut &stream)? {
            Envelope::Response { body, .. } => body.map_err(io::Error::other)?,
            _ => return Err(io::ErrorKind::InvalidData.into()),
        };
    }
    Ok(stream)
}
