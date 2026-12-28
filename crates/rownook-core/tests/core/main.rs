//! Tests with real databases. Those with a server run when `ROWNOOK_SERVERS` names it, see `CONTRIBUTING.md`.

mod commands;
mod desk;
mod dumps;
mod files;
mod harm;
mod mysql;
mod postgres;
mod stranger;
mod tables;
mod transfer;
mod tunnel;

use rownook_core::wire::mysql::{Login, MySql};
use rownook_core::wire::target::Endpoint;
use rownook_core::wire::tls::{Encryption, Mode};
use std::time::Duration;

/// One line of the list: a name, an address and the password of root.
pub(crate) struct Place {
    pub(crate) name: String,
    pub(crate) port: u16,
    pub(crate) password: String,
}

pub(crate) fn places(start: &str) -> Vec<Place> {
    let list = std::env::var("ROWNOOK_SERVERS").expect("ROWNOOK_SERVERS lists the servers");
    let places: Vec<Place> = list
        .split(';')
        .filter(|line| line.starts_with(start))
        .map(|line| {
            let mut parts = line.split(',');
            let mut next = || parts.next().expect("name,port,password").to_owned();
            Place {
                name: next(),
                port: next().parse().expect("a port"),
                password: next(),
            }
        })
        .collect();
    assert!(!places.is_empty(), "no server that starts with {start}");
    places
}

pub(crate) fn login(place: &Place) -> Login {
    Login {
        endpoint: Endpoint::Host {
            host: "127.0.0.1".to_owned(),
            port: place.port,
            tunnel: None,
        },
        port: place.port,
        user: "root".to_owned(),
        password: place.password.clone(),
        database: None,
        encryption: Encryption {
            mode: Mode::Offered,
            authorities: None,
            pinned: None,
        },
        timeout: Duration::from_secs(20),
    }
}

pub(crate) async fn mysqls() -> Vec<(String, MySql)> {
    let mut sessions = Vec::new();
    for place in places("m") {
        let session = MySql::open(login(&place))
            .await
            .unwrap_or_else(|problem| panic!("{}: {problem}", place.name));
        sessions.push((place.name, session));
    }
    sessions
}
