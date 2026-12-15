//! Diagnostics client for the authenticated socket of the installation's host agent.

use super::{Host, Preview, Reason, Release, Snapshot, Target};
use futures_util::{FutureExt, future::BoxFuture};
use uuid::Uuid;

#[derive(Default)]
pub(super) struct LocalHost {
    #[cfg(target_os = "linux")]
    socket: Option<linux::Socket>,
}

impl LocalHost {
    pub(super) fn from_env() -> Self {
        Self {
            #[cfg(target_os = "linux")]
            socket: linux::Socket::configured(
                std::env::var_os("ERP4US_RESTART_AGENT_SOCKET").map(std::path::PathBuf::from),
                std::env::var("ERP4US_RESTART_AGENT_UID").ok().as_deref(),
            ),
        }
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn fixture(
        path: std::path::PathBuf,
        uid: u32,
        deadline: std::time::Duration,
    ) -> Self {
        Self {
            socket: Some(linux::Socket::new(path, uid, deadline, deadline)),
        }
    }
}

impl Host for LocalHost {
    fn snapshot(&self, _target: Target) -> BoxFuture<'_, Result<Snapshot, Reason>> {
        async move {
            #[cfg(target_os = "linux")]
            if let Some(socket) = &self.socket {
                return socket.snapshot(_target).await;
            }
            Err(Reason::HostUnavailable)
        }
        .boxed()
    }

    fn releases(&self) -> BoxFuture<'_, Result<Vec<Release>, Reason>> {
        async move {
            #[cfg(target_os = "linux")]
            if let Some(socket) = &self.socket {
                return socket.releases().await;
            }
            Err(Reason::HostUnavailable)
        }
        .boxed()
    }

    fn compare_and_run(
        &self,
        _actor: Uuid,
        _preview: Preview,
    ) -> BoxFuture<'_, Result<Reason, Reason>> {
        async move {
            #[cfg(target_os = "linux")]
            if let Some(socket) = &self.socket {
                return socket.execute(_actor, _preview).await;
            }
            Err(Reason::HostUnavailable)
        }
        .boxed()
    }
}

#[cfg(target_os = "linux")]
mod linux {
    use super::{Preview, Reason, Release, Snapshot, Target};
    use crate::restart::Progress;
    use serde::{Deserialize, Serialize};
    use std::{path::PathBuf, time::Duration};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::UnixStream,
        sync::Semaphore,
        time::{Instant, timeout_at},
    };
    use uuid::Uuid;

    /// A dispatch carries the preview with both image references.
    const MAX_MESSAGE: u64 = 4096;
    const MAX_REPLY: u64 = 16 * 1024;
    const DEADLINE: Duration = Duration::from_secs(45);
    /// Pulling an image and waiting for health takes longer than a restart.
    const UPDATE_DEADLINE: Duration = Duration::from_secs(900);

    pub(super) struct Socket {
        path: PathBuf,
        uid: u32,
        deadline: Duration,
        update_deadline: Duration,
        in_flight: Semaphore,
    }

    #[derive(Serialize)]
    #[serde(tag = "operation", rename_all = "snake_case")]
    enum Request {
        Snapshot { target: Target },
        Releases,
        Execute { dispatch: Dispatch },
    }

    #[derive(Serialize)]
    struct Dispatch {
        actor_id: Uuid,
        preview: Preview,
        confirm: bool,
    }

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Reply {
        Snapshot(Snapshot),
        Releases(Releases),
        Progress(Progress),
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Releases {
        services: Vec<Release>,
    }

    impl Socket {
        pub(super) fn new(
            path: PathBuf,
            uid: u32,
            deadline: Duration,
            update_deadline: Duration,
        ) -> Self {
            Self {
                path,
                uid,
                deadline,
                update_deadline,
                in_flight: Semaphore::new(1),
            }
        }

        pub(super) fn configured(path: Option<PathBuf>, uid: Option<&str>) -> Option<Self> {
            let path = path.filter(|path| path.is_absolute())?;
            let uid = uid?.parse().ok()?;
            Some(Self::new(path, uid, DEADLINE, UPDATE_DEADLINE))
        }

        pub(super) async fn snapshot(&self, target: Target) -> Result<Snapshot, Reason> {
            match self.exchange(Request::Snapshot { target }).await? {
                Reply::Snapshot(snapshot) if !snapshot.revision.is_nil() => Ok(snapshot),
                Reply::Progress(progress) => match progress.reason {
                    Reason::TargetDenied | Reason::RecoveryRequired | Reason::NoChange => {
                        Err(progress.reason)
                    }
                    _ => Err(Reason::HostUnavailable),
                },
                _ => Err(Reason::HostUnavailable),
            }
        }

        pub(super) async fn releases(&self) -> Result<Vec<Release>, Reason> {
            match self.exchange(Request::Releases).await? {
                Reply::Releases(releases) => Ok(releases.services),
                _ => Err(Reason::HostUnavailable),
            }
        }

        pub(super) async fn execute(
            &self,
            actor_id: Uuid,
            preview: Preview,
        ) -> Result<Reason, Reason> {
            let operation = preview.target.operation;
            let request = Request::Execute {
                dispatch: Dispatch {
                    actor_id,
                    preview,
                    confirm: true,
                },
            };
            match self.exchange(request).await? {
                Reply::Progress(progress) if progress.reason.succeeded(operation) => {
                    Ok(progress.reason)
                }
                Reply::Progress(progress) => Err(progress.reason),
                _ => Err(Reason::RecoveryRequired),
            }
        }

        async fn exchange(&self, request: Request) -> Result<Reply, Reason> {
            // The agent serves requests serially. Avoid queuing socket work in Diagnostics.
            let _slot = self
                .in_flight
                .try_acquire()
                .map_err(|_| Reason::HostUnavailable)?;
            let bytes = serde_json::to_vec(&request).map_err(|_| Reason::HostUnavailable)?;
            if bytes.len() as u64 > MAX_MESSAGE {
                return Err(Reason::HostUnavailable);
            }
            let deadline = Instant::now()
                + match &request {
                    Request::Execute { dispatch }
                        if !dispatch.preview.target.operation.is_restart() =>
                    {
                        self.update_deadline
                    }
                    _ => self.deadline,
                };
            let mut stream = timeout_at(deadline, UnixStream::connect(&self.path))
                .await
                .ok()
                .and_then(Result::ok)
                .ok_or(Reason::HostUnavailable)?;
            if !stream.peer_cred().is_ok_and(|peer| peer.uid() == self.uid) {
                return Err(Reason::HostUnavailable);
            }

            // From the first write onward a lost reply does not rule out dispatch.
            let invalid_reply = match request {
                Request::Snapshot { .. } | Request::Releases => Reason::HostUnavailable,
                Request::Execute { .. } => Reason::RecoveryRequired,
            };
            let bytes = timeout_at(deadline, async {
                stream.write_all(&bytes).await?;
                stream.shutdown().await?;
                let mut reply = Vec::new();
                stream.take(MAX_REPLY + 1).read_to_end(&mut reply).await?;
                Ok::<_, std::io::Error>(reply)
            })
            .await
            .ok()
            .and_then(Result::ok)
            .filter(|reply| reply.len() as u64 <= MAX_REPLY)
            .ok_or(invalid_reply)?;
            let reply = serde_json::from_slice(&bytes).map_err(|_| invalid_reply)?;
            if let Reply::Progress(progress) = &reply
                && (progress.reason == Reason::OwnerUnavailable
                    || progress.reason.state() != progress.state)
            {
                return Err(invalid_reply);
            }
            Ok(reply)
        }
    }

    #[cfg(test)]
    #[test]
    fn socket_requires_explicit_absolute_path_and_numeric_uid() {
        let absolute = || Some(PathBuf::from("/run/fixture/agent.sock"));
        assert!(Socket::configured(None, Some("42")).is_none());
        assert!(Socket::configured(Some("agent.sock".into()), Some("42")).is_none());
        assert!(Socket::configured(absolute(), None).is_none());
        assert!(Socket::configured(absolute(), Some("operator")).is_none());
        assert!(Socket::configured(absolute(), Some("42")).is_some());
    }
}
