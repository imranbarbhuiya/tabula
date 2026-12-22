use std::io;
use std::net::SocketAddr;

#[derive(Debug, thiserror::Error)]
pub enum ShellError {
    #[error("failed to listen on {addr}")]
    Bind {
        addr: SocketAddr,
        #[source]
        source: io::Error,
    },

    #[error("the shell server failed")]
    Serve(#[source] io::Error),
}
