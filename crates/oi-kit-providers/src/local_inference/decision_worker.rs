use std::path::PathBuf;
use std::sync::Mutex;

use oi_kit_provider_types::decision::{DecisionRequest, DecisionResponse};
use oi_kit_provider_types::errors::ProviderError;
use tokio::sync::{mpsc, oneshot, watch};

use crate::local_inference::mlx::DecisionModel;

enum Command {
    Evaluate(
        PathBuf,
        DecisionRequest,
        oneshot::Sender<Result<DecisionResponse, ProviderError>>,
    ),
    Evict(String, oneshot::Sender<bool>),
}

#[derive(Clone)]
struct Worker {
    commands: mpsc::Sender<Command>,
    loaded: watch::Receiver<Option<String>>,
}

static WORKER: Mutex<Option<Worker>> = Mutex::new(None);

fn existing_worker() -> Option<Worker> {
    WORKER
        .lock()
        .expect("decision worker lock poisoned")
        .as_ref()
        .filter(|worker| !worker.commands.is_closed())
        .cloned()
}

struct Resident {
    id: String,
    path: PathBuf,
    model: DecisionModel,
}

fn evaluate_on_worker(
    resident: &mut Option<Resident>,
    loaded: &watch::Sender<Option<String>>,
    path: PathBuf,
    request: DecisionRequest,
) -> Result<DecisionResponse, ProviderError> {
    if let Some(current) = resident.as_mut() {
        if current.id == request.model && current.path == path {
            return current.model.evaluate(request);
        }
    }
    loaded.send_replace(None);
    drop(resident.take());
    let model = DecisionModel::load(&path)?;
    let current = resident.insert(Resident {
        id: request.model.clone(),
        path,
        model,
    });
    loaded.send_replace(Some(current.id.clone()));
    current.model.evaluate(request)
}

fn run(mut requests: mpsc::Receiver<Command>, loaded: watch::Sender<Option<String>>) {
    let mut resident = None;
    while let Some(command) = requests.blocking_recv() {
        match command {
            Command::Evaluate(path, request, reply) => {
                if reply.is_closed() {
                    continue;
                }
                let result = evaluate_on_worker(&mut resident, &loaded, path, request);
                let _ = reply.send(result);
            }
            Command::Evict(id, reply) => {
                let evicted = resident.as_ref().is_some_and(|current| current.id == id);
                if evicted {
                    loaded.send_replace(None);
                    resident = None;
                }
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
        if let Some(worker) = slot.as_ref().filter(|worker| !worker.commands.is_closed()) {
            worker.commands.clone()
        } else {
            let (tx, rx) = mpsc::channel(1);
            let (status, loaded) = watch::channel(None);
            std::thread::Builder::new()
                .name("goose-local-decisions".into())
                .spawn(move || run(rx, status))
                .map_err(|error| ProviderError::ExecutionError(error.to_string()))?;
            *slot = Some(Worker {
                commands: tx.clone(),
                loaded,
            });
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

pub(crate) fn loaded() -> Option<String> {
    existing_worker()?.loaded.borrow().clone()
}

pub(crate) async fn evict(id: &str) -> Result<bool, ProviderError> {
    let Some(worker) = existing_worker() else {
        return Ok(false);
    };
    let (tx, rx) = oneshot::channel();
    worker
        .commands
        .send(Command::Evict(id.to_owned(), tx))
        .await
        .map_err(stopped)?;
    rx.await.map_err(stopped)
}
