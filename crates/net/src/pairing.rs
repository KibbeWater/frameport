//! Pairing with a short code.
//!
//! The listening device shows a code and the user types it on the other one.
//! Both run SPAKE2 over a QUIC connection, then prove to each other that they
//! derived the same key. Each proof also covers both certificates and a secret
//! exported from the TLS session. Someone relaying between two TLS sessions
//! has different values on each side, so the proofs fail even when the code is
//! forwarded unchanged. One exchange allows one guess and nothing can be
//! tested offline.
//!
//! ```text
//! connecting side            listening side
//! Hello, share          ->
//!                       <-   Hello, share
//! proof                 ->   checks proof, uses up the code
//!                       <-   proof, name and roles
//! name and roles        ->   stores the pairing
//! stores the pairing    <-   end of stream, or an error
//! closes the connection ->   paired
//! ```
//!
//! Each side starts to call the other one only when that one has stored the
//! pairing. An earlier call would be refused like one from a stranger.

use crate::{
    node::{Inner, Node, remote_identity, show_address},
    tls::{self, ALPN_PAIR, Policy},
    wire::{self, Hello, Reply, Sender},
};
use blake3::Hash;
use frameport_core::{Error, ErrorCode, PeerId, Result, Stage, Timestamp, peer::Roles};
use quinn::{Connection, RecvStream};
use rand::Rng;
use rustls::pki_types::CertificateDer;
use serde::{Deserialize, Serialize};
use spake2::{Ed25519Group, Identity as Name, Password, Spake2};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    sync::oneshot,
    time::{Instant, timeout},
};

const CODE_LIFETIME: Duration = Duration::from_secs(120);
const MAX_ATTEMPTS: u32 = 3;
const CODE_DIGITS: usize = 8;
const EXCHANGE_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_MESSAGE: u32 = 4096;
const MAX_NAME_CHARS: usize = 64;

/// What this device tells the other one, once the code is confirmed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeviceCard {
    pub name: String,
    pub roles: Roles,
}

/// A device that proved it knows the code.
#[derive(Clone, Debug, PartialEq)]
pub struct PairedPeer {
    pub id: PeerId,
    pub name: String,
    pub roles: Roles,
    /// `host:port` it was reached at.
    pub address: String,
}

fn failed(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::PairingFailed, Stage::Preflight, message)
}

/// The code currently shown on this device, if any.
#[derive(Default)]
pub(crate) struct Slot(Mutex<Option<Session>>);

struct Session {
    invitation: Option<String>,
    expected: Option<PeerId>,
    /// Tells this code apart from a later one.
    id: u64,
    code: String,
    card: DeviceCard,
    attempts_left: u32,
    expires: Instant,
    outcome: oneshot::Sender<Result<Confirmed>>,
}

/// The listening side of a successful exchange, before it is stored.
struct Confirmed {
    peer: PairedPeer,
    connection: Connection,
    /// Whether the peer was stored. The other device waits for this.
    stored: oneshot::Sender<bool>,
}

struct Attempt {
    id: u64,
    code: String,
    left: u32,
}

impl Slot {
    pub fn is_open(&self) -> bool {
        self.0.lock().unwrap().as_ref().is_some_and(|s| s.expires > Instant::now())
    }

    pub fn cancel(&self) {
        if let Some(session) = self.0.lock().unwrap().take() {
            let _ = session.outcome.send(Err(cancelled()));
        }
    }

    fn open(&self, session: Session) {
        self.cancel();
        *self.0.lock().unwrap() = Some(session);
    }

    /// Counts the guess before it is made, so parallel or abandoned exchanges
    /// cannot add guesses.
    fn begin(&self, peer: &PeerId) -> Option<Attempt> {
        let mut slot = self.0.lock().unwrap();
        let session = slot.as_mut().filter(|s| s.expires > Instant::now() && s.attempts_left > 0)?;
        if session.invitation.is_some() && session.expected.as_ref() != Some(peer) {
            return None;
        }
        session.attempts_left -= 1;
        Some(Attempt { id: session.id, code: session.code.clone(), left: session.attempts_left })
    }

    pub(crate) fn invitation(&self) -> Option<String> {
        self.0.lock().unwrap().as_ref().filter(|s| s.expires > Instant::now())?.invitation.clone()
    }

    pub(crate) fn expect(&self, invitation: &str, peer: PeerId) -> bool {
        let mut slot = self.0.lock().unwrap();
        let Some(s) = slot
            .as_mut()
            .filter(|s| s.invitation.as_deref() == Some(invitation) && s.expires > Instant::now())
        else {
            return false;
        };
        s.expected = Some(peer);
        true
    }

    /// Ends the session after its last attempt failed.
    fn fail(&self, attempt: &Attempt) {
        if attempt.left == 0
            && let Some(session) = self.take(attempt.id)
        {
            let _ = session
                .outcome
                .send(Err(failed("The code was entered wrongly too often. Show a new code and try again.")));
        }
    }

    fn take(&self, id: u64) -> Option<Session> {
        self.0.lock().unwrap().take_if(|s| s.id == id)
    }
}

fn cancelled() -> Error {
    Error::new(ErrorCode::Cancelled, Stage::Preflight, "Pairing was cancelled.")
}

/// A code on display. Dropping it withdraws the code.
pub struct PendingPairing {
    pub code: String,
    pub expires_at: Timestamp,
    pub addresses: Vec<String>,
    id: u64,
    expires: Instant,
    outcome: oneshot::Receiver<Result<Confirmed>>,
    node: Arc<Inner>,
}

impl PendingPairing {
    /// Resolves when a device paired, the code expired, too many guesses
    /// failed, or pairing was cancelled.
    ///
    /// `store` has to make the device trusted, in the directory too. The other
    /// device hears of success only after that. Its calls are accepted from
    /// then on, and it accepts calls once this returns.
    pub async fn wait<T, F: Future<Output = Result<T>>>(
        mut self,
        store: impl FnOnce(PairedPeer) -> F,
    ) -> Result<T> {
        let Confirmed { peer, connection, stored } = self.confirmed().await?;
        let result = store(peer).await;
        let _ = stored.send(result.is_ok());
        // `respond` closes it if the other device does not.
        connection.closed().await;
        result
    }

    async fn confirmed(&mut self) -> Result<Confirmed> {
        tokio::select! {
            r = &mut self.outcome => return r.unwrap_or_else(|_| Err(lost_at_end())),
            () = tokio::time::sleep_until(self.expires) => {}
        }
        if self.node.pairing.take(self.id).is_some() {
            return Err(failed("The code expired. Show a new code and try again."));
        }
        // The code was accepted just in time. That exchange has its own limit.
        (&mut self.outcome).await.unwrap_or_else(|_| Err(lost_at_end()))
    }
}

impl Drop for PendingPairing {
    fn drop(&mut self) {
        self.node.pairing.take(self.id);
    }
}

impl Node {
    /// Creates a code to show on this device. Replaces any earlier code.
    pub fn pair_listen(&self, card: DeviceCard) -> Result<PendingPairing> {
        self.listen_for(card, None)
    }

    pub(crate) fn listen_for(&self, card: DeviceCard, invitation: Option<String>) -> Result<PendingPairing> {
        let mut rng = rand::rng();
        let digits: String = (0..CODE_DIGITS).map(|_| char::from(b'0' + rng.random_range(0..10u8))).collect();
        let id = rng.random();
        let expires = Instant::now() + CODE_LIFETIME;
        let (tx, outcome) = oneshot::channel();
        let addresses = self.addresses()?;
        self.0.pairing.open(Session {
            invitation,
            expected: None,
            id,
            code: digits.clone(),
            card,
            attempts_left: MAX_ATTEMPTS,
            expires,
            outcome: tx,
        });
        let now = Timestamp::now().unix_millis().unwrap_or_default();
        Ok(PendingPairing {
            code: format!("{}-{}", &digits[..CODE_DIGITS / 2], &digits[CODE_DIGITS / 2..]),
            expires_at: Timestamp::from_unix_millis(now + CODE_LIFETIME.as_millis() as i64),
            addresses,
            id,
            expires,
            outcome,
            node: self.0.clone(),
        })
    }

    /// Withdraws the code on display.
    pub fn pair_cancel(&self) {
        self.0.pairing.cancel();
    }

    /// Pairs with the device at `address` using the code it shows. The other
    /// device has stored this one when `store` is called, see
    /// [`PendingPairing::wait`].
    ///
    /// If the connection drops at the very end, or `store` fails, the other
    /// device may already have stored this one. Pairing again is safe.
    pub async fn pair_connect<T, F: Future<Output = Result<T>>>(
        &self,
        address: &str,
        code: &str,
        card: &DeviceCard,
        store: impl FnOnce(PairedPeer) -> F,
    ) -> Result<T> {
        let code: String = code.chars().filter(|c| !matches!(c, '-' | ' ')).collect();
        if code.len() != CODE_DIGITS || !code.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::invalid(format!("A pairing code has {CODE_DIGITS} digits.")));
        }
        let tls = tls::client_config(&self.0.identity, Policy::AnyKey, ALPN_PAIR, &self.0.config)?;
        let connection = if let Some(id) = address.strip_prefix("fp1-") {
            let (peer, addr) = self.0.internet.join(id).await?;
            let conn = self.0.dial(&[addr], tls).await?;
            if remote_identity(&conn)?.0 != peer {
                return Err(failed("The introduced device did not match."));
            }
            conn
        } else {
            self.0.dial(&[address.to_owned()], tls).await?
        };
        let result = timeout(EXCHANGE_TIMEOUT, self.initiate(&connection, &code, card))
            .await
            .unwrap_or_else(|_| Err(failed("The other device did not finish pairing in time.")));
        let result = match result {
            Ok(peer) => store(peer).await,
            Err(e) => Err(e),
        };
        // Tells the other device that it can call this one.
        connection.close(wire::CLOSE_DONE, b"");
        result
    }

    async fn initiate(&self, connection: &Connection, code: &str, card: &DeviceCard) -> Result<PairedPeer> {
        let (id, certificate) = remote_identity(connection)?;
        if id == *self.peer_id() {
            return Err(Error::invalid("This is the address of this device. Enter the other one's address."));
        }
        let (send, mut recv) = connection.open_bi().await.map_err(|e| wire::connection_error(&e))?;
        let mut send = Sender::new(send);
        let binding = Binding::new(connection, self.0.identity.certificate(), &certificate)?;
        let (exchange, share) =
            Spake2::<Ed25519Group>::start_a(&Password::new(code), &binding.client(), &binding.server());
        send.send(&Hello::new(&self.0.config.protocol), MAX_MESSAGE).await?;
        send.send(&share, MAX_MESSAGE).await?;

        let hello: Hello = wire::read(&mut recv, MAX_MESSAGE).await?;
        wire::negotiate(&self.0.config.protocol, &hello)?;
        let their_share: Vec<u8> = wire::read::<Reply<_>>(&mut recv, MAX_MESSAGE).await??;
        let key = exchange.finish(&their_share).map_err(|_| failed("The pairing exchange was malformed."))?;
        let proofs = binding.proofs(&key, &share, &their_share);
        send.send(proofs.client.as_bytes(), MAX_MESSAGE).await?;

        let (proof, theirs): ([u8; 32], DeviceCard) =
            wire::read::<Reply<_>>(&mut recv, MAX_MESSAGE).await??;
        // `Hash` compares in constant time.
        if proofs.server != Hash::from_bytes(proof) {
            return Err(failed("The other device could not prove that it knows the code. Do not trust it."));
        }
        send.send(card, MAX_MESSAGE).await?;
        send.finish();
        // The listening side ends the stream once it has stored this device.
        match wire::read_optional::<Reply<()>>(&mut recv, MAX_MESSAGE).await? {
            None => Ok(paired(id, theirs, connection)),
            Some(reply) => Err(reply.err().unwrap_or_else(|| failed("The pairing exchange was malformed."))),
        }
    }
}

/// Listening side of one exchange.
pub(crate) async fn respond(inner: &Inner, connection: &Connection, peer: PeerId) {
    let result = timeout(EXCHANGE_TIMEOUT, exchange(inner, connection, peer)).await;
    if let Ok(Err(e)) = &result {
        tracing::info!(code = ?e.code, "pairing attempt failed: {e}");
    }
    // The connecting side closes first, so nothing in flight is lost.
    let _ = timeout(Duration::from_secs(2), connection.closed()).await;
    connection.close(wire::CLOSE_DONE, b"");
}

/// Counts an exchange as failed unless it succeeds, however it ends.
struct Guess<'a> {
    slot: &'a Slot,
    attempt: Attempt,
}

impl Drop for Guess<'_> {
    fn drop(&mut self) {
        // Does nothing after success, when the session is already gone.
        self.slot.fail(&self.attempt);
    }
}

async fn exchange(inner: &Inner, connection: &Connection, peer: PeerId) -> Result<()> {
    let (send, mut recv) = connection.accept_bi().await.map_err(|e| wire::connection_error(&e))?;
    let mut send = Sender::new(send);
    let hello: Hello = wire::read(&mut recv, MAX_MESSAGE).await?;
    send.send(&Hello::new(&inner.config.protocol), MAX_MESSAGE).await?;
    if let Err(e) = wire::negotiate(&inner.config.protocol, &hello) {
        send.finish();
        return Err(e);
    }
    let result = verify_and_swap(inner, connection, peer, &mut send, &mut recv).await;
    if let Err(e) = &result {
        // The peer is not trusted, so it learns only pairing failures.
        let reply = if e.code == ErrorCode::PairingFailed { e.clone() } else { failed("Pairing failed.") };
        let _ = send.send(&Reply::<()>::Err(reply), MAX_MESSAGE).await;
    }
    send.finish();
    result
}

async fn verify_and_swap(
    inner: &Inner,
    connection: &Connection,
    peer: PeerId,
    send: &mut Sender,
    recv: &mut RecvStream,
) -> Result<()> {
    let their_share: Vec<u8> = wire::read(recv, MAX_MESSAGE).await?;
    let guess =
        Guess { attempt: inner.pairing.begin(&peer).ok_or_else(wire::no_code_shown)?, slot: &inner.pairing };
    let (_, certificate) = remote_identity(connection)?;
    let binding = Binding::new(connection, &certificate, inner.identity.certificate())?;
    let (exchange, share) = Spake2::<Ed25519Group>::start_b(
        &Password::new(&guess.attempt.code),
        &binding.client(),
        &binding.server(),
    );
    let key = exchange.finish(&their_share).map_err(|_| failed("The pairing exchange was malformed."))?;
    let proofs = binding.proofs(&key, &their_share, &share);
    send.send(&Reply::Ok(share), MAX_MESSAGE).await?;

    let proof: [u8; 32] = wire::read(recv, MAX_MESSAGE).await?;
    if proofs.client != Hash::from_bytes(proof) {
        return Err(failed(match guess.attempt.left {
            0 => "The code is wrong. Show a new code on the other device and try again.".to_owned(),
            1 => "The code is wrong. One attempt is left.".to_owned(),
            n => format!("The code is wrong. {n} attempts are left."),
        }));
    }
    // From here the code is used up, whatever happens next.
    let session = inner.pairing.take(guess.attempt.id).ok_or_else(wire::no_code_shown)?;
    // Dropping `session` on an error reports the lost connection.
    send.send(&Reply::Ok((*proofs.server.as_bytes(), &session.card)), MAX_MESSAGE).await?;
    let theirs: DeviceCard = wire::read(recv, MAX_MESSAGE).await?;
    let (stored, answer) = oneshot::channel();
    let peer = paired(peer, theirs, connection);
    let _ = session.outcome.send(Ok(Confirmed { peer, connection: connection.clone(), stored }));
    match answer.await {
        Ok(true) => Ok(()),
        _ => Err(failed("The other device could not save the pairing. Show a new code there and try again.")),
    }
}

fn lost_at_end() -> Error {
    failed("The connection was lost while pairing. Show a new code and try again.")
}

fn paired(id: PeerId, card: DeviceCard, connection: &Connection) -> PairedPeer {
    // Direction overrides could make one name look like another.
    let hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}')
    };
    let name: String = card.name.chars().filter(|c| !hidden(*c)).take(MAX_NAME_CHARS).collect();
    let name = match name.trim() {
        "" => "Unnamed device".to_owned(),
        name => name.to_owned(),
    };
    PairedPeer { id, name, roles: card.roles, address: show_address(connection.remote_address()) }
}

/// Values that differ between any two TLS sessions.
struct Binding {
    exporter: [u8; 32],
    client: Hash,
    server: Hash,
}

struct Proofs {
    client: Hash,
    server: Hash,
}

impl Binding {
    fn new(connection: &Connection, client: &CertificateDer, server: &CertificateDer) -> Result<Self> {
        let mut exporter = [0; 32];
        connection
            .export_keying_material(&mut exporter, b"EXPORTER-frameport-pairing", b"")
            .map_err(|_| failed("The secure session could not be bound to the code."))?;
        Ok(Self { exporter, client: blake3::hash(client), server: blake3::hash(server) })
    }

    fn client(&self) -> Name {
        Name::new(self.client.as_bytes())
    }

    fn server(&self) -> Name {
        Name::new(self.server.as_bytes())
    }

    fn proofs(&self, key: &[u8], client_share: &[u8], server_share: &[u8]) -> Proofs {
        let key = blake3::derive_key("frameport.net pairing confirmation v1", key);
        // Every part has a fixed length: SPAKE2 already rejected other shares.
        let proof = |side: &[u8; 6]| {
            blake3::Hasher::new_keyed(&key)
                .update(side)
                .update(&self.exporter)
                .update(self.client.as_bytes())
                .update(self.server.as_bytes())
                .update(client_share)
                .update(server_share)
                .finalize()
        };
        Proofs { client: proof(b"client"), server: proof(b"server") }
    }
}
