//! Keep network work off Phoenix's synchronous reducers. Completed metadata
//! re-enters through the native gateway stream as a local message update.
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::{Link, SITE, Site, embeds, native};

struct Job {
    id: String,
    revision: u64,
    site: Site,
    body: Vec<u8>,
    links: Vec<Link>,
}
struct Revision {
    number: u64,
    site: Site,
    links: Vec<Link>,
}
static REVISIONS: Mutex<BTreeMap<String, Revision>> = Mutex::new(BTreeMap::new());
static NEXT_REVISION: AtomicU64 = AtomicU64::new(1);
static WORKER: OnceLock<Option<mpsc::SyncSender<Job>>> = OnceLock::new();

pub(super) fn current(id: &str, revision: u64, site: &Site) -> bool {
    SITE.read()
        .is_ok_and(|selected| selected.as_ref() == Some(site))
        && REVISIONS.lock().is_ok_and(|known| {
            known
                .get(id)
                .is_some_and(|known| known.number == revision && &known.site == site)
        })
}

pub(super) fn cancel(body: &[u8]) {
    if body.len() > 512 * 1024 {
        return;
    }
    let Ok(event) = serde_json::from_slice::<Value>(body) else {
        return;
    };
    let Ok(mut revisions) = REVISIONS.lock() else {
        return;
    };
    if let Some(id) = event.get("id").and_then(Value::as_str) {
        revisions.remove(id);
    }
    if let Some(ids) = event.get("ids").and_then(Value::as_array) {
        for id in ids.iter().filter_map(Value::as_str) {
            revisions.remove(id);
        }
    }
}

pub(super) fn replace(body: &[u8]) -> Option<Vec<u8>> {
    let site = SITE.read().ok()?.as_ref()?.clone();
    if body.len() > 512 * 1024 {
        return None;
    }
    let message: Value = serde_json::from_slice(body).ok()?;
    let id = message.get("id")?.as_str()?.to_owned();
    let known = REVISIONS
        .lock()
        .ok()?
        .get(&id)
        .filter(|known| known.site == site)
        .map(|known| known.links.clone())
        .unwrap_or_default();
    let mut missing = false;
    let replacement = site.incoming_with_known(body, &known, |url| match embeds::cached(url) {
        Some(embed) => embed,
        None => {
            missing = true;
            None
        }
    });
    if replacement.is_none() {
        if message.get("content").is_some() {
            REVISIONS.lock().ok()?.remove(&id);
        }
        return None;
    }
    let revision = NEXT_REVISION.fetch_add(1, Ordering::Relaxed);
    let mut links = if let Some(content) = message.get("content").and_then(Value::as_str) {
        site.replace(content)
            .map_or_else(Vec::new, |result| result.links)
    } else {
        known
    };
    if let Some(embeds) = message.get("embeds").and_then(Value::as_array) {
        for embed in embeds {
            if let Some(result) = embed
                .get("url")
                .and_then(Value::as_str)
                .and_then(|url| site.replace(url))
            {
                for link in result.links {
                    if !links
                        .iter()
                        .any(|known| known.replacement == link.replacement)
                    {
                        links.push(link);
                    }
                }
            }
        }
    }
    {
        let mut revisions = REVISIONS.lock().ok()?;
        if revisions.len() >= 512 {
            revisions.pop_first();
        }
        revisions.insert(
            id.clone(),
            Revision {
                number: revision,
                site: site.clone(),
                links: links.clone(),
            },
        );
    }
    if missing {
        let sender = WORKER.get_or_init(|| {
            let (sender, receiver) = mpsc::sync_channel::<Job>(32);
            let receiver = Arc::new(Mutex::new(receiver));
            let mut started = 0;
            for index in 0..4 {
                let receiver = Arc::clone(&receiver);
                if std::thread::Builder::new()
                    .name(format!("flarecord-embeds-{index}"))
                    .spawn(move || {
                        loop {
                            let job = match receiver.lock() {
                                Ok(receiver) => match receiver.recv() {
                                    Ok(job) => job,
                                    Err(_) => return,
                                },
                                Err(_) => return,
                            };
                            if current(&job.id, job.revision, &job.site) {
                                complete(job);
                            }
                        }
                    })
                    .is_ok()
                {
                    started += 1;
                }
            }
            (started != 0).then_some(sender)
        });
        if let Some(sender) = sender {
            let _ = sender.try_send(Job {
                id,
                revision,
                site,
                body: body.to_vec(),
                links,
            });
        }
    }
    replacement
}

fn complete(job: Job) {
    let deadline = Instant::now() + Duration::from_secs(12);
    let Some(replacement) = job
        .site
        .incoming_with_known(&job.body, &job.links, |url| embeds::fetch(url, deadline))
    else {
        return;
    };
    if !current(&job.id, job.revision, &job.site) {
        return;
    }
    let Ok(message) = serde_json::from_slice::<Value>(&replacement) else {
        return;
    };
    let update = json!({"op":0,"s":null,"t":"MESSAGE_UPDATE","d":{
        "id":message["id"],"channel_id":message["channel_id"],"embeds":message["embeds"]
    }});
    native::inject(job.id, job.revision, job.site, update.to_string());
}
