use std::sync::Arc;

// A live run owns one waiting instance even when no connections are out.
pub(crate) struct Instances<T, L> {
    waiting: Arc<T>,
    connected: Vec<Arc<T>>,
    exclusive: L,
}

impl<T, L> Instances<T, L> {
    pub(crate) fn new(first: Arc<T>, exclusive: L) -> Self {
        Self {
            waiting: first,
            connected: Vec::new(),
            exclusive,
        }
    }

    pub(crate) fn waiting(&self) -> Arc<T> {
        self.waiting.clone()
    }

    pub(crate) fn replace(&mut self, next: Arc<T>) {
        self.connected
            .push(std::mem::replace(&mut self.waiting, next));
    }

    pub(crate) fn release(&mut self, pipe: &Arc<T>, close: impl FnOnce(&T)) {
        if let Some(i) = self.connected.iter().position(|p| Arc::ptr_eq(p, pipe)) {
            close(pipe);
            self.connected.swap_remove(i);
        }
    }

    pub(crate) fn shutdown<R>(
        self,
        withdraw: impl FnOnce() -> R,
        cancel: impl Fn(&T),
        close: impl Fn(&T),
    ) -> R {
        let result = withdraw();
        for pipe in &self.connected {
            cancel(pipe);
        }
        cancel(&self.waiting);
        for pipe in self.connected {
            close(&pipe);
        }
        close(&self.waiting);
        drop(self.exclusive);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct Lock<'a>(&'a RefCell<Vec<String>>);

    impl Drop for Lock<'_> {
        fn drop(&mut self) {
            self.0.borrow_mut().push("unlock".into());
        }
    }

    #[test]
    fn replace_release_and_drain() {
        for (release, expected) in [
            (vec![], vec![1, 2, 3]),
            (vec![1usize, 1], vec![2, 3]),
            (vec![2, 1, 3], vec![3]),
        ] {
            let log = RefCell::new(Vec::new());
            let mut run = Instances::new(Arc::new(1), Lock(&log));
            let first = run.waiting();
            run.replace(Arc::new(2));
            let second = run.waiting();
            run.replace(Arc::new(3));
            let pipes = [first, second, run.waiting()];
            for id in release {
                run.release(&pipes[id - 1], |pipe| assert_ne!(*pipe, 3));
                assert_eq!(*run.waiting(), 3);
            }
            assert_eq!(run.connected.len() + 1, expected.len());
            let result = run.shutdown(
                || {
                    log.borrow_mut().push("withdraw".into());
                    Err::<(), _>("failed")
                },
                |id| log.borrow_mut().push(format!("cancel {id}")),
                |id| log.borrow_mut().push(format!("close {id}")),
            );
            assert_eq!(result, Err("failed"));
            let mut order = vec!["withdraw".to_owned()];
            for action in ["cancel", "close"] {
                order.extend(expected.iter().map(|id| format!("{action} {id}")));
            }
            order.push("unlock".to_owned());
            assert_eq!(log.into_inner(), order);
        }
    }
}
