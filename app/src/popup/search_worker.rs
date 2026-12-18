//! Runs Quick Paste searches on a background thread, so typing in the
//! search box never waits for the database.

use std::path::PathBuf;
use std::thread;

use ditto_core::search::SearchOptions;
use ditto_core::{Clip, History};

/// One page of search results to read.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct SearchRequest {
    pub(super) generation: u64,
    pub(super) database: PathBuf,
    /// Changes when the database is switched or restored, so the thread
    /// opens the file again even when its path stays the same.
    pub(super) database_generation: u64,
    pub(super) group_id: i64,
    pub(super) query: String,
    pub(super) options: SearchOptions,
    pub(super) starred_only: bool,
    pub(super) offset: u32,
    pub(super) limit: u32,
}

pub(super) struct SearchReply {
    pub(super) request: SearchRequest,
    pub(super) result: Result<Vec<Clip>, String>,
}

/// The sending half of the worker. Dropping it ends the thread.
pub(super) struct SearchWorker {
    requests: async_channel::Sender<SearchRequest>,
}

impl SearchWorker {
    /// Starts the thread and returns the worker and where its replies arrive.
    pub(super) fn start() -> std::io::Result<(Self, async_channel::Receiver<SearchReply>)> {
        let (requests, incoming) = async_channel::unbounded::<SearchRequest>();
        let (replies, outgoing) = async_channel::unbounded();
        thread::Builder::new()
            .name("ditto-search".into())
            .spawn(move || run(incoming, replies))?;
        Ok((Self { requests }, outgoing))
    }

    /// Queues a request. Returns false when the thread has stopped.
    pub(super) fn send(&self, request: SearchRequest) -> bool {
        self.requests.try_send(request).is_ok()
    }
}

fn run(
    incoming: async_channel::Receiver<SearchRequest>,
    replies: async_channel::Sender<SearchReply>,
) {
    let mut reader: Option<((PathBuf, u64), History)> = None;
    while let Ok(mut request) = incoming.recv_blocking() {
        // Only the newest request matters; earlier ones were typed over.
        while let Ok(newer) = incoming.try_recv() {
            request = newer;
        }
        let result = search(&mut reader, &request);
        if replies
            .send_blocking(SearchReply { request, result })
            .is_err()
        {
            break;
        }
    }
}

fn search(
    reader: &mut Option<((PathBuf, u64), History)>,
    request: &SearchRequest,
) -> Result<Vec<Clip>, String> {
    let key = (request.database.clone(), request.database_generation);
    if reader.as_ref().is_none_or(|(open, _)| *open != key) {
        *reader = None;
        let history = History::open_reader(&request.database).map_err(|error| error.to_string())?;
        *reader = Some((key, history));
    }
    let (_, history) = reader.as_ref().expect("reader was just opened");
    history
        .quick_paste_search_page(
            request.group_id,
            &request.query,
            request.options,
            request.starred_only,
            request.offset,
            request.limit,
        )
        .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use ditto_core::ROOT_GROUP_ID;

    #[test]
    fn searches_pages_on_the_background_thread() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let database = dir.path().join("history.sqlite3");
        let mut history = History::open(&database)?;
        for index in 0..5 {
            history.capture(&format!("needle {index}"))?;
        }
        history.capture("haystack")?;
        let (worker, replies) = SearchWorker::start()?;
        let request = SearchRequest {
            generation: 1,
            database,
            database_generation: 0,
            group_id: ROOT_GROUP_ID,
            query: "needle".into(),
            options: SearchOptions::default(),
            starred_only: false,
            offset: 2,
            limit: 2,
        };
        assert!(worker.send(request.clone()));
        let reply = replies.recv_blocking()?;
        assert_eq!(reply.request, request);
        let previews: Vec<_> = reply
            .result
            .map_err(anyhow::Error::msg)?
            .into_iter()
            .map(|clip| clip.preview)
            .collect();
        assert_eq!(previews, ["needle 2", "needle 1"]);

        let missing = SearchRequest {
            generation: 2,
            database: dir.path().join("missing.sqlite3"),
            ..request
        };
        assert!(worker.send(missing));
        assert!(replies.recv_blocking()?.result.is_err());
        Ok(())
    }
}
