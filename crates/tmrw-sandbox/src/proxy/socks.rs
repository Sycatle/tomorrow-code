//! SOCKS5, `CONNECT` only and without authentication.

use std::io;
use std::net::IpAddr;

use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::Client;
use super::tls::Admission;
use super::upstream::{OpenError, Upstream};

pub(super) async fn serve(upstream: &Upstream, mut client: Client) -> io::Result<()> {
    let mut greeting = [0u8; 2];
    client.read_exact(&mut greeting).await?;
    let mut methods = vec![0u8; usize::from(greeting[1])];
    client.read_exact(&mut methods).await?;
    if !methods.contains(&0) {
        return client.write_all(&[5, 0xff]).await;
    }
    client.write_all(&[5, 0]).await?;

    let mut head = [0u8; 4];
    client.read_exact(&mut head).await?;
    let host = match head[3] {
        1 => {
            let mut octets = [0u8; 4];
            client.read_exact(&mut octets).await?;
            IpAddr::from(octets).to_string()
        }
        4 => {
            let mut octets = [0u8; 16];
            client.read_exact(&mut octets).await?;
            IpAddr::from(octets).to_string()
        }
        3 => {
            let length = client.read_u8().await?;
            let mut name = vec![0u8; usize::from(length)];
            client.read_exact(&mut name).await?;
            String::from_utf8_lossy(&name).into_owned()
        }
        _ => return reply(&mut client, 8).await,
    };
    let port = client.read_u16().await?;
    if head[1] != 1 {
        return reply(&mut client, 7).await;
    }
    let admission = upstream.admit(&host);
    if matches!(admission, Admission::Full) {
        // 1 is "general SOCKS server failure".
        return reply(&mut client, 1).await;
    }
    match upstream.open(&host, port).await {
        Ok(stream) => {
            reply(&mut client, 0).await?;
            upstream.tunnel(&host, admission, client, stream).await
        }
        // 4 is "host unreachable", 2 "connection not allowed by ruleset".
        Err(OpenError::Unreachable(_)) => reply(&mut client, 4).await,
        Err(OpenError::Denied(_)) => reply(&mut client, 2).await,
    }
}

async fn reply(client: &mut Client, code: u8) -> io::Result<()> {
    client.write_all(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0]).await
}
