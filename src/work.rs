use std::{
    io,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Phase {
    #[default]
    Scan,
    Compress,
    Verify,
    Publish,
}

#[derive(Clone, Default)]
pub struct Progress {
    pub phase: Phase,
    pub item: String,
    pub count: usize,
    pub bytes: u64,
}

pub struct Work<'a> {
    cancel: &'a AtomicBool,
    publish: &'a mut dyn FnMut(Progress),
    current: Progress,
    last_update: Option<Instant>,
}

impl<'a> Work<'a> {
    pub fn new(cancel: &'a AtomicBool, publish: &'a mut dyn FnMut(Progress)) -> Self {
        Self {
            cancel,
            publish,
            current: Progress::default(),
            last_update: None,
        }
    }

    pub fn check(&self) -> io::Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            // Interrupted would make io::copy retry a canceled transfer.
            Err(io::Error::other("Canceled"))
        } else {
            Ok(())
        }
    }

    pub fn item(&mut self, phase: Phase, name: &str) -> io::Result<()> {
        if phase != self.current.phase {
            self.last_update = None;
            self.current = Progress {
                phase,
                ..Default::default()
            };
        }
        self.current.count += 1;
        name.clone_into(&mut self.current.item);
        self.advance(0)
    }

    pub fn advance(&mut self, bytes: u64) -> io::Result<()> {
        self.current.bytes += bytes;
        if self
            .last_update
            .is_none_or(|last| last.elapsed() >= Duration::from_millis(50))
        {
            (self.publish)(self.current.clone());
            self.last_update = Some(Instant::now());
        }
        self.check()
    }
}
