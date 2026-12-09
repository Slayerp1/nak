//! The signed self-update of `nak`, which reads its manifest and binary from the releases of the repository on GitHub.
//! Every byte it installs passes the manifest signature and the sha256 that the signature covers.
#![forbid(unsafe_code)]

mod fetch;
