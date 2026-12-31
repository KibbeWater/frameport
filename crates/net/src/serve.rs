//! Runs one call from a paired controller against the local worker.

use crate::{
    node::Membership,
    wire::{self, Reply, Request, Sender},
};
use frameport_core::{
    Error, PeerId, Result,
    peer::Caller,
    traits::{ByteStream, WorkerEndpoint, unavailable},
};
use futures::StreamExt;
use quinn::RecvStream;
use serde::Serialize;
use std::{sync::Arc, time::Duration};
use tokio::{io::AsyncReadExt, time::timeout};

/// A request frame must arrive within this time.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// `peer` comes from the certificate of the connection.
pub async fn call(
    worker: Option<Arc<dyn WorkerEndpoint>>,
    membership: Option<Arc<dyn Membership>>,
    peer: PeerId,
    send: Sender,
    mut recv: RecvStream,
    max: u32,
) {
    let mut reply = Replier { send, max };
    let request = timeout(REQUEST_TIMEOUT, wire::read::<Request>(&mut recv, max))
        .await
        .unwrap_or_else(|_| Err(unavailable("The request did not arrive in time.")));
    let result = match (request, worker) {
        (Ok(Request::Members { members }), _) => match membership {
            Some(membership) => reply.send(membership.exchange(&peer, members).await).await,
            None => reply.refuse(unavailable("The other device does not share its devices right now.")).await,
        },
        (Ok(request), Some(worker)) => {
            dispatch(&*worker, &Caller::Peer(peer), request, recv, &mut reply).await
        }
        (Ok(_), None) => {
            reply.refuse(unavailable("The other device does not accept renders right now.")).await
        }
        (Err(e), _) => reply.refuse(e).await,
    };
    match result {
        Ok(()) => reply.send.finish(),
        // The stream is reset, which the controller sees as an interrupted call.
        Err(e) => tracing::debug!(code = ?e.code, "call ended early: {e}"),
    }
}

struct Replier {
    send: Sender,
    max: u32,
}

impl Replier {
    async fn send<T: Serialize>(&mut self, result: Result<T>) -> Result<()> {
        let frame = match wire::encode(&result, self.max) {
            Ok(frame) => frame,
            Err(e) => wire::encode(&Reply::<()>::Err(e), self.max)?,
        };
        self.send.write(frame).await
    }

    async fn refuse(&mut self, e: Error) -> Result<()> {
        self.send::<()>(Err(e)).await
    }
}

async fn dispatch(
    worker: &dyn WorkerEndpoint,
    caller: &Caller,
    request: Request,
    recv: RecvStream,
    reply: &mut Replier,
) -> Result<()> {
    match request {
        Request::Info => reply.send(worker.info(caller).await).await,
        Request::Diff { revision } => reply.send(worker.diff(caller, &revision).await).await,
        Request::Missing { wanted } => reply.send(worker.missing(caller, &wanted).await).await,
        Request::PutBlob { digest, size, offset } => {
            let Some(rest) = size.checked_sub(offset) else {
                return reply
                    .refuse(Error::invalid("The resume offset is past the end of the object."))
                    .await;
            };
            // Flow control holds the sender back while the worker writes. When
            // the worker returns early, dropping `recv` tells the sender to stop.
            let data: ByteStream = Box::pin(recv.take(rest));
            reply.send(worker.put_blob(caller, &digest, size, offset, data).await).await
        }
        Request::Activate { revision } => reply.send(worker.activate(caller, &revision).await).await,
        Request::Offer { offer } => reply.send(worker.offer(caller, &offer).await).await,
        Request::JobStatus { job, attempt } => {
            reply.send(worker.job_status(caller, &job, attempt).await).await
        }
        Request::Cancel { job, attempt } => reply.send(worker.cancel(caller, &job, attempt).await).await,
        Request::Acknowledge { job, attempt } => {
            reply.send(worker.acknowledge(caller, &job, attempt).await).await
        }
        Request::Members { .. } => unreachable!("answered before the worker is asked"),
        Request::Updates { after } => {
            let mut updates = match worker.updates(caller, after).await {
                Ok(updates) => updates,
                Err(e) => return reply.refuse(e).await,
            };
            reply.send(Ok(())).await?;
            // A quiet stream would otherwise outlive a controller that left.
            let gone = reply.send.stopped();
            tokio::pin!(gone);
            loop {
                tokio::select! {
                    () = &mut gone => return Ok(()),
                    update = updates.next() => match update {
                        Some(update) => reply.send(update).await?,
                        None => return Ok(()),
                    },
                }
            }
        }
        Request::OpenArtifact { job, attempt, kind, offset } => {
            let data = match worker.open_artifact(caller, &job, attempt, kind, offset).await {
                Ok(data) => data,
                Err(e) => return reply.refuse(e).await,
            };
            reply.send(Ok(())).await?;
            reply.send.copy(data).await?
        }
    }
}
