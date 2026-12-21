use starship_protocol::vehicle_ipc::{Action, CommandStatus};
use tokio::{
    sync::{mpsc, oneshot, watch},
    time::{timeout_at, Duration, Instant},
};

const CAPACITY: usize = 8;
// Leave time for the infotainment relay to receive the result.
const REQUEST_TIMEOUT: Duration = Duration::from_millis(500);

#[derive(Clone)]
pub struct Queue(watch::Receiver<Option<mpsc::Sender<Pending>>>);

pub struct SessionQueue {
    route: watch::Sender<Option<mpsc::Sender<Pending>>>,
    pending: Option<mpsc::Receiver<Pending>>,
}

pub struct Pending {
    action: Action,
    deadline: Instant,
    result: oneshot::Sender<CommandStatus>,
}

pub fn channel() -> (Queue, SessionQueue) {
    let (route, queue) = watch::channel(None);
    (
        Queue(queue),
        SessionQueue {
            route,
            pending: None,
        },
    )
}

impl Queue {
    pub async fn submit(&self, action: Action) -> CommandStatus {
        let Some(queue) = self.0.borrow().clone() else {
            return CommandStatus::Unavailable;
        };
        let (result, reply) = oneshot::channel();
        let deadline = Instant::now() + REQUEST_TIMEOUT;
        match queue.try_send(Pending {
            action,
            deadline,
            result,
        }) {
            Ok(()) => match timeout_at(deadline, reply).await {
                Ok(Ok(status)) => status,
                Ok(Err(_)) => CommandStatus::Unavailable,
                Err(_) => CommandStatus::Expired,
            },
            Err(mpsc::error::TrySendError::Full(_)) => CommandStatus::Busy,
            Err(mpsc::error::TrySendError::Closed(_)) => CommandStatus::Unavailable,
        }
    }
}

impl SessionQueue {
    pub fn open(&mut self) {
        let (send, receive) = mpsc::channel(CAPACITY);
        self.pending = Some(receive);
        self.route.send_replace(Some(send));
    }

    pub fn clear(&mut self) {
        self.route.send_replace(None);
        self.pending = None;
    }

    pub async fn recv(&mut self) -> Option<Pending> {
        match &mut self.pending {
            Some(queue) => queue.recv().await,
            None => std::future::pending().await,
        }
    }
}

impl Pending {
    pub fn action(&self) -> &Action {
        &self.action
    }

    pub fn is_live(&self) -> bool {
        !self.result.is_closed() && Instant::now() < self.deadline
    }

    pub fn finish(self, status: CommandStatus) {
        if self.result.is_closed() {
            return;
        }
        let status = if Instant::now() >= self.deadline {
            CommandStatus::Expired
        } else {
            status
        };
        let _ = self.result.send(status);
    }

    pub fn dispatch(self, send: impl FnOnce(Action) -> CommandStatus) {
        if self.result.is_closed() {
            return;
        }
        let status = if Instant::now() >= self.deadline {
            CommandStatus::Expired
        } else {
            send(self.action)
        };
        let _ = self.result.send(status);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        future::{poll_fn, Future},
        task::Poll,
    };

    async fn enqueue(queue: &Queue, value: i16) -> impl Future<Output = CommandStatus> + '_ {
        let mut request = Box::pin(queue.submit(action(value)));
        poll_fn(|context| {
            assert!(request.as_mut().poll(context).is_pending());
            Poll::Ready(())
        })
        .await;
        request
    }

    fn action(tenths_celsius: i16) -> Action {
        Action::SetCabinTemperature { tenths_celsius }
    }

    #[tokio::test]
    async fn dispatches_fifo_and_reports_saturation() {
        let (queue, mut session) = channel();
        assert_eq!(queue.submit(action(200)).await, CommandStatus::Unavailable);
        session.open();

        let mut replies = Vec::new();
        for value in 0..CAPACITY as i16 {
            replies.push(enqueue(&queue, value).await);
        }
        assert_eq!(queue.submit(action(200)).await, CommandStatus::Busy);

        for (expected, reply) in replies.into_iter().enumerate() {
            session.recv().await.unwrap().dispatch(|action| {
                let Action::SetCabinTemperature { tenths_celsius } = action;
                assert_eq!(i16::try_from(expected).unwrap(), tenths_celsius);
                CommandStatus::Unsupported
            });
            assert_eq!(reply.await, CommandStatus::Unsupported);
        }
    }

    #[tokio::test]
    async fn clears_pending_requests_before_a_new_session() {
        let (queue, mut session) = channel();
        session.open();
        let pending = enqueue(&queue, 200).await;
        assert_eq!(session.pending.as_ref().unwrap().len(), 1);

        session.clear();
        session.open();
        assert_eq!(pending.await, CommandStatus::Unavailable);
        assert_eq!(session.pending.as_ref().unwrap().len(), 0);
    }

    #[tokio::test]
    async fn skips_expired_requests_and_dropped_waiters() {
        let (result, reply) = oneshot::channel();
        Pending {
            action: action(200),
            deadline: Instant::now(),
            result,
        }
        .dispatch(|_| panic!("expired request was dispatched"));
        assert_eq!(reply.await.unwrap(), CommandStatus::Expired);

        let (result, reply) = oneshot::channel();
        drop(reply);
        Pending {
            action: action(200),
            deadline: Instant::now() + REQUEST_TIMEOUT,
            result,
        }
        .dispatch(|_| panic!("abandoned request was dispatched"));
    }
}
