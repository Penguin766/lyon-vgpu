//! Where lyon-ctl's commands report their steps: the terminal, or, on a
//! thread of the interactive interface, that thread's own sink (its VM's
//! line in the list, then the status line). Commands say what they do with
//! `say!`, never `println!`, so the same code runs under both.

use std::cell::RefCell;
use std::process::Stdio;

type Sink = Box<dyn Fn(&str)>;

thread_local! {
    static SINK: RefCell<Option<Sink>> = const { RefCell::new(None) };
}

/// One step, or a few lines: each line goes to the sink, or to stdout.
pub fn say(text: &str) {
    SINK.with(|s| match &*s.borrow() {
        Some(f) => text.lines().filter(|l| !l.trim().is_empty()).for_each(|l| f(l.trim_end())),
        None => println!("{text}"),
    });
}

/// From now on, this thread's steps go to `f`.
pub fn to(f: impl Fn(&str) + 'static) {
    SINK.with(|s| *s.borrow_mut() = Some(Box::new(f)));
}

/// Whether this thread reports to a sink rather than the terminal: then the
/// tools a command runs must not write to the terminal either.
pub fn quiet() -> bool {
    SINK.with(|s| s.borrow().is_some())
}

/// For a tool's stdout or stderr: the terminal's, or nothing.
pub fn child_output() -> Stdio {
    if quiet() { Stdio::null() } else { Stdio::inherit() }
}

#[macro_export]
macro_rules! say {
    ($($arg:tt)*) => { $crate::report::say(&format!($($arg)*)) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn a_threads_sink_takes_its_lines() {
        let got = Arc::new(Mutex::new(Vec::new()));
        let g = got.clone();
        std::thread::spawn(move || {
            assert!(!quiet());
            to(move |l| g.lock().unwrap().push(l.to_string()));
            assert!(quiet());
            say!("one\n\n  two  ");
        })
        .join()
        .unwrap();
        assert_eq!(*got.lock().unwrap(), ["one", "  two"]);
        // Other threads still print.
        assert!(!quiet());
    }
}
