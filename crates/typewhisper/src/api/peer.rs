//! Who is on the other end of a connection to the API. Every user of the
//! computer reaches 127.0.0.1, so, as on Windows, the server only answers
//! processes of the user it runs for. The kernel lists each TCP socket with
//! its owner in `/proc/net/tcp`; the client's socket is the one whose local
//! address is the peer's.
//!
//! Inside Flatpak the sandbox shares the network with the host, so the list
//! holds the host's sockets too. Sockets of other users show the overflow
//! user there, which never matches.

use std::fs;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4};
use std::os::unix::fs::MetadataExt;

/// Whether the client of the connection from `peer` to `local` runs as the
/// same user as this process. False when that cannot be told.
pub fn same_user(local: SocketAddr, peer: SocketAddr) -> bool {
    let (SocketAddr::V4(local), SocketAddr::V4(peer)) = (local, peer) else {
        return false;
    };
    let Ok(me) = fs::metadata("/proc/self").map(|m| m.uid()) else {
        return false;
    };
    fs::read_to_string("/proc/net/tcp")
        .ok()
        .and_then(|table| owner(&table, peer, local))
        == Some(me)
}

/// The owner of the socket from `from` to `to` in a `/proc/net/tcp` table.
pub fn owner(table: &str, from: SocketAddrV4, to: SocketAddrV4) -> Option<u32> {
    table.lines().skip(1).find_map(|line| {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let (local, remote, uid) = (fields.get(1)?, fields.get(2)?, fields.get(7)?);
        (address(local)? == from && address(remote)? == to)
            .then(|| uid.parse().ok())
            .flatten()
    })
}

/// `0100007F:2312`: the address as the kernel keeps it, in hex, then the port.
fn address(text: &str) -> Option<SocketAddrV4> {
    let (ip, port) = text.split_once(':')?;
    let ip = u32::from_str_radix(ip, 16).ok()?;
    let port = u16::from_str_radix(port, 16).ok()?;
    Some(SocketAddrV4::new(Ipv4Addr::from(ip.to_ne_bytes()), port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_owner_of_the_client_socket() {
        let host = |port| SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
        // Hex addresses as a little-endian kernel writes them.
        let localhost = format!("{:08X}", u32::from_ne_bytes([127, 0, 0, 1]));
        let table = format!(
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
             0: {localhost}:2312 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 1 1\n\
             1: {localhost}:2312 {localhost}:C350 01 00000000:00000000 00:00000000 00000000  1000        0 2 1\n\
             2: {localhost}:C350 {localhost}:2312 01 00000000:00000000 00:00000000 00000000  1001        0 3 1\n"
        );
        assert_eq!(owner(&table, host(50000), host(8978)), Some(1001));
        assert_eq!(owner(&table, host(8978), host(50000)), Some(1000));
        assert_eq!(owner(&table, host(50001), host(8978)), None);
    }

    #[test]
    fn knows_its_own_connections() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let client = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (server, peer) = listener.accept().unwrap();
        assert!(same_user(server.local_addr().unwrap(), peer));
        drop(client);
    }
}
