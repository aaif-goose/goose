use std::path::PathBuf;
use std::sync::Mutex;

use oi_kit_provider_types::decision::{DecisionRequest, DecisionResponse};
use oi_kit_provider_types::errors::ProviderError;
use tokio::sync::{mpsc, oneshot};

use crate::mlx::DecisionModel;

enum Command {
    Evaluate(
        PathBuf,
        DecisionRequest,
        oneshot::Sender<Result<DecisionResponse, ProviderError>>,
    ),
    Loaded(oneshot::Sender<Option<String>>),
    Evict(String, oneshot::Sender<bool>),
}

static WORKER: Mutex<Option<mpsc::Sender<Command>>> = Mutex::new(None);

fn existing_worker() -> Option<mpsc::Sender<Command>> {
    WORKER
        .lock()
        .expect("decision worker lock poisoned")
        .as_ref()
        .filter(|tx| !tx.is_closed())
        .cloned()
}

struct Resident {
    id: String,
    path: PathBuf,
    model: DecisionModel,
}

fn evaluate_on_worker(
    resident: &mut Option<Resident>,
    path: PathBuf,
    request: DecisionRequest,
) -> Result<DecisionResponse, ProviderError> {
    if let Some(current) = resident.as_mut() {
        if current.id == request.model && current.path == path {
            return current.model.evaluate(request);
        }
    }
    drop(resident.take());
    let model = DecisionModel::load(&path)?;
    resident
        .insert(Resident {
            id: request.model.clone(),
            path,
            model,
        })
        .model
        .evaluate(request)
}

fn run(mut requests: mpsc::Receiver<Command>) {
    let mut resident = None;
    while let Some(command) = requests.blocking_recv() {
        match command {
            Command::Evaluate(path, request, reply) => {
                if reply.is_closed() {
                    continue;
                }
                let result = evaluate_on_worker(&mut resident, path, request);
                let _ = reply.send(result);
            }
            Command::Loaded(reply) => {
                let _ = reply.send(resident.as_ref().map(|current| current.id.clone()));
            }
            Command::Evict(id, reply) => {
                let evicted = resident.take_if(|current| current.id == id).is_some();
                let _ = reply.send(evicted);
            }
        }
    }
}

fn stopped(_: impl std::fmt::Display) -> ProviderError {
    ProviderError::ExecutionError("Local decision worker stopped".into())
}

pub(crate) async fn evaluate(
    path: PathBuf,
    request: DecisionRequest,
) -> Result<DecisionResponse, ProviderError> {
    let worker = {
        let mut slot = WORKER.lock().expect("decision worker lock poisoned");
        if let Some(worker) = slot.as_ref().filter(|tx| !tx.is_closed()) {
            worker.clone()
        } else {
            let (tx, rx) = mpsc::channel(1);
            std::thread::Builder::new()
                .name("goose-local-decisions".into())
                .spawn(move || run(rx))
                .map_err(|error| ProviderError::ExecutionError(error.to_string()))?;
            *slot = Some(tx.clone());
            tx
        }
    };
    let (tx, rx) = oneshot::channel();
    worker
        .send(Command::Evaluate(path, request, tx))
        .await
        .map_err(stopped)?;
    rx.await.map_err(stopped)?
}

pub(crate) async fn loaded() -> Result<Option<String>, ProviderError> {
    let Some(worker) = existing_worker() else {
        return Ok(None);
    };
    let (tx, rx) = oneshot::channel();
    worker.send(Command::Loaded(tx)).await.map_err(stopped)?;
    rx.await.map_err(stopped)
}

pub(crate) async fn evict(id: &str) -> Result<bool, ProviderError> {
    let Some(worker) = existing_worker() else {
        return Ok(false);
    };
    let (tx, rx) = oneshot::channel();
    worker
        .send(Command::Evict(id.to_owned(), tx))
        .await
        .map_err(stopped)?;
    rx.await.map_err(stopped)
}
