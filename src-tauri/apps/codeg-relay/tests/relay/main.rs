//! The relay over real sockets: an in-process relay on 127.0.0.1 driven by
//! WebSocket clients playing the Host and the Devices. The relay only
//! forwards bytes, so the payloads here are arbitrary.

mod common;
mod device;
mod drain;
mod host;
mod http;
mod limits;
mod srn;
