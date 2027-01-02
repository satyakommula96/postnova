// SPDX-License-Identifier: GPL-3.0-only

//! The renderer thread: its job queue, the documents it keeps, and the work it does for each job.

use super::*;

pub(crate) enum Job {
    Render {
        key: u64,
        html: String,
        options: Options,
        reply: oneshot::Sender<Result<Page, String>>,
    },
    Paint {
        key: u64,
        generation: u64,
        strips: Vec<usize>,
        reply: oneshot::Sender<Result<Strips, String>>,
    },
    LinkAt {
        key: u64,
        x: f32,
        y: f32,
        reply: oneshot::Sender<Option<String>>,
    },
    Select {
        key: u64,
        generation: u64,
        span: Option<((f32, f32), (f32, f32))>,
        unit: Unit,
        strips: Vec<usize>,
        reply: oneshot::Sender<Result<Selection, String>>,
    },
    /// Lets go of documents no longer held.
    Tidy,
}

/// Keys whose jobs are still wanted.
pub(crate) type Live = Arc<Mutex<Wanted>>;

#[derive(Default)]
pub(crate) struct Wanted {
    /// Messages on screen; `None` until [`Renderer::retain`] is first
    /// called, meaning all of them.
    pub(crate) shown: Option<HashSet<u64>>,
    /// Pages being rendered whole ([`Renderer::render_all`], to print),
    /// wanted whether on screen or not.
    pub(crate) whole: HashSet<u64>,
    /// Pages in use, on screen or not ([`Renderer::hold`]); `None` until
    /// first said.
    pub(crate) held: Option<HashSet<u64>>,
}

impl Wanted {
    fn on_screen(&self, key: u64) -> bool {
        self.whole.contains(&key) || self.shown.as_ref().is_some_and(|k| k.contains(&key))
    }
}

/// A rendered document, kept for link lookups and further painting.
pub(crate) struct Kept {
    pub(crate) key: u64,
    pub(crate) generation: u64,
    pub(crate) doc: BaseDocument,
    pub(crate) painting: Painting,
}

/// What is needed to paint the strips of a page.
pub(crate) struct Painting {
    pub(crate) options: Options,
    pub(crate) scale: f32,
    pub(crate) height: u32,
    /// Pictures that dark mode leaves alone.
    pub(crate) pictures: Vec<Picture>,
    /// The page's strips: the top of each (physical), and its place.
    pub(crate) strips: Vec<(u32, Place)>,
    /// Physical rows the text selection covers, to repaint when it changes.
    pub(crate) selected_rows: Option<(u32, u32)>,
}

/// The next job to run: link lookups first (a click is waiting), then
/// renders (a message is waiting to show), then the rest of long pages.
pub(crate) fn next_job(queue: &mut VecDeque<Job>) -> Option<Job> {
    let position = queue
        .iter()
        .position(|j| matches!(j, Job::LinkAt { .. } | Job::Select { .. }))
        .or_else(|| queue.iter().position(|j| matches!(j, Job::Render { .. })))
        .or(if queue.is_empty() { None } else { Some(0) })?;
    queue.remove(position)
}

pub(crate) fn run(rx: std::sync::mpsc::Receiver<Job>, live: Live) {
    // Remote fetches run here; documents stay on this thread.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("fetch runtime");
    let mut documents: VecDeque<Kept> = VecDeque::new();
    let mut queue: VecDeque<Job> = VecDeque::new();
    // Renders waiting for remote images. They wait here, not on this
    // thread, so other messages and link clicks are served meanwhile.
    let mut waiting: Vec<Waiting> = Vec::new();
    let mut generations = 0u64;
    let is_live = |key: u64| {
        live.lock()
            .map(|l| l.whole.contains(&key) || l.shown.as_ref().is_none_or(|k| k.contains(&key)))
            .unwrap_or(true)
    };

    loop {
        // Finish renders whose downloads are done (or took too long).
        let mut i = 0;
        while i < waiting.len() {
            let w = &mut waiting[i];
            w.started.doc.handle_messages();
            let gone = !is_live(w.key);
            if !gone && w.started.waiting() && Instant::now() < w.deadline {
                i += 1;
                continue;
            }
            let w = waiting.swap_remove(i);
            if gone {
                let _ = w.reply.send(Err(CANCELLED.to_owned()));
                continue;
            }
            let finished =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| finish(w.started)))
                    .or_else(|_| {
                        tracing::warn!("render crashed; retrying without scroll-area expansion");
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            render(&w.html, w.options, runtime.handle(), false)
                        }))
                    })
                    .map_err(|_| "the renderer crashed on this message".to_string());
            let result = keep(
                &mut documents,
                &mut generations,
                &live,
                w.key,
                w.since,
                finished,
            );
            let _ = w.reply.send(result);
        }

        if queue.is_empty() {
            if waiting.is_empty() {
                match rx.recv() {
                    Ok(job) => queue.push_back(job),
                    Err(_) => break,
                }
            } else {
                match rx.recv_timeout(Duration::from_millis(40)) {
                    Ok(job) => queue.push_back(job),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        }
        queue.extend(rx.try_iter());
        let Some(job) = next_job(&mut queue) else {
            continue;
        };
        tidy(&mut documents, &live);
        match job {
            Job::Tidy => {}
            Job::Render {
                key,
                html,
                options,
                reply,
            } => {
                let superseded = queue
                    .iter()
                    .any(|j| matches!(j, Job::Render { key: k, .. } if *k == key));
                if superseded || !is_live(key) {
                    let _ = reply.send(Err(CANCELLED.to_owned()));
                    continue;
                }
                // A new render of a message replaces one still waiting.
                if let Some(i) = waiting.iter().position(|w| w.key == key) {
                    let _ = waiting.swap_remove(i).reply.send(Err(CANCELLED.to_owned()));
                }
                let since = Instant::now();
                let attempt = |expand: bool| {
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        start(&html, options, runtime.handle(), expand)
                    }))
                };
                // If a render crashes, try once more without expanding scroll
                // areas before giving up on the message.
                let started = attempt(true)
                    .or_else(|_| {
                        tracing::warn!("render crashed; retrying without scroll-area expansion");
                        attempt(false)
                    })
                    .map_err(|_| "the renderer crashed on this message".to_string());
                match started {
                    Ok(started) if started.waiting() => waiting.push(Waiting {
                        key,
                        started,
                        deadline: since + REMOTE_WAIT,
                        since,
                        html,
                        options,
                        reply,
                    }),
                    Ok(started) => {
                        let finished =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                finish(started)
                            }))
                            .or_else(|_| {
                                tracing::warn!(
                                    "render crashed; retrying without scroll-area expansion"
                                );
                                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                    render(&html, options, runtime.handle(), false)
                                }))
                            })
                            .map_err(|_| "the renderer crashed on this message".to_string());
                        let result = keep(
                            &mut documents,
                            &mut generations,
                            &live,
                            key,
                            since,
                            finished,
                        );
                        let _ = reply.send(result);
                    }
                    Err(e) => {
                        tracing::warn!("render failed: {e}");
                        let _ = reply.send(Err(e));
                    }
                }
            }
            Job::Paint {
                key,
                generation,
                strips,
                reply,
            } => {
                let superseded = queue
                    .iter()
                    .any(|j| matches!(j, Job::Render { key: k, .. } if *k == key));
                let kept = documents.iter_mut().find(|k| k.key == key);
                let result = match kept {
                    _ if superseded || !is_live(key) => Err(CANCELLED.to_owned()),
                    Some(kept) if kept.generation == generation => {
                        let painted =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                paint_strips(&mut kept.doc, &kept.painting, strips)
                            }));
                        match painted {
                            Ok(tiles) => Ok(Strips { tiles }),
                            Err(_) => {
                                documents.retain(|k| k.key != key);
                                Err("the renderer crashed on this message".to_owned())
                            }
                        }
                    }
                    // Rendered again meanwhile.
                    Some(_) => Err(CANCELLED.to_owned()),
                    None => Err(EVICTED.to_owned()),
                };
                let _ = reply.send(result);
            }
            Job::Select {
                key,
                generation,
                span,
                unit,
                strips,
                reply,
            } => {
                // Only the latest of selections queued for the page.
                if queue
                    .iter()
                    .any(|j| matches!(j, Job::Select { key: k, .. } if *k == key))
                {
                    let _ = reply.send(Err(CANCELLED.to_owned()));
                    continue;
                }
                let result = match documents.iter_mut().find(|k| k.key == key) {
                    Some(kept) if kept.generation == generation => {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            select(&mut kept.doc, &mut kept.painting, span, unit, &strips)
                        }))
                        .map_err(|_| "the renderer crashed on this message".to_owned())
                    }
                    Some(_) => Err(CANCELLED.to_owned()),
                    None => Err(EVICTED.to_owned()),
                };
                let _ = reply.send(result);
            }
            Job::LinkAt { key, x, y, reply } => {
                let link = documents
                    .iter()
                    .find(|k| k.key == key)
                    .and_then(|k| link_at(&k.doc, x, y));
                let _ = reply.send(link);
            }
        }
    }
}

/// A render waiting for its remote images.
pub(crate) struct Waiting {
    pub(crate) key: u64,
    pub(crate) started: Started,
    pub(crate) deadline: Instant,
    pub(crate) since: Instant,
    /// For a retry, should finishing crash.
    pub(crate) html: String,
    pub(crate) options: Options,
    pub(crate) reply: oneshot::Sender<Result<Page, String>>,
}

/// Keeps a finished render's document for painting and link lookups, and
/// returns its page.
pub(crate) fn keep(
    documents: &mut VecDeque<Kept>,
    generations: &mut u64,
    live: &Live,
    key: u64,
    since: Instant,
    finished: Result<(BaseDocument, Painting, Page), String>,
) -> Result<Page, String> {
    match finished {
        Ok((doc, painting, mut page)) => {
            *generations += 1;
            page.key = key;
            page.generation = *generations;
            documents.retain(|k| k.key != key);
            documents.push_back(Kept {
                key,
                generation: *generations,
                doc,
                painting,
            });
            evict(documents, live);
            tracing::debug!(
                width = page.width,
                height = page.height,
                blocked = page.blocked,
                strips = page.places.len(),
                ms = since.elapsed().as_millis() as u64,
                "rendered email"
            );
            Ok(page)
        }
        Err(e) => {
            tracing::warn!("render failed: {e}");
            Err(e)
        }
    }
}

/// Lets go of the documents of pages no longer in use.
fn tidy(documents: &mut VecDeque<Kept>, live: &Live) {
    if let Ok(live) = live.lock()
        && let Some(held) = &live.held
    {
        documents.retain(|k| held.contains(&k.key) || live.on_screen(k.key));
    }
}

/// Lets go of the oldest documents beyond [`KEEP_DOCUMENTS`] (when it is
/// not known which are in use), or else [`MAX_DOCUMENTS`], sparing those of
/// messages on screen as long as there are others.
pub(crate) fn evict(documents: &mut VecDeque<Kept>, live: &Live) {
    tidy(documents, live);
    let Ok(live) = live.lock() else { return };
    let most = if live.held.is_some() {
        MAX_DOCUMENTS
    } else {
        KEEP_DOCUMENTS
    };
    while documents.len() > most {
        match documents.iter().position(|k| !live.on_screen(k.key)) {
            Some(index) => {
                documents.remove(index);
            }
            None if documents.len() > MAX_DOCUMENTS => {
                documents.pop_front();
            }
            None => break,
        }
    }
}
