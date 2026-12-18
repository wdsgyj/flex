//! One in-flight language handoff per stream. Waiting senders belong to bindings.
use super::*;

pub(super) fn configure_stream(
    s: &mut State,
    request: u64,
    timeout: u64,
    bytes: &[u8],
    signals: &mut Vec<Signal>,
) -> R<()> {
    let method = std::str::from_utf8(bytes).map_err(|_| 25u32)?;
    if method.is_empty()
        || method.contains('\0')
        || timeout > crate::resources::current().call.timeout_ms as u64
    {
        return Err(1);
    }
    #[cfg(all(unix, not(target_os = "ios")))]
    let wire = id(s)?;
    let r = s.requests.get_mut(&request).ok_or(STREAM_CLOSED)?;
    let stream = r.stream.as_mut().ok_or(MODE_MISMATCH)?;
    if stream.configured || r.deadline.is_some() || !r.method.is_empty() {
        return Err(1);
    }
    r.method = method.into();
    r.deadline = (timeout != 0).then(|| Instant::now() + Duration::from_millis(timeout));
    #[cfg(all(unix, not(target_os = "ios")))]
    if let Some(RemoteRequest::Outgoing { peer, endpoint, .. }) = r.remote.clone() {
        r.remote = Some(RemoteRequest::Outgoing {
            peer,
            endpoint: endpoint.clone(),
            wire,
        });
        let frame = crate::data::inline(r.args.as_ref().ok_or(CLOSED)?)
            .map_err(|e| e as u32)
            .and_then(|body| {
                Frame::payload(
                    remote::STREAM_OPEN,
                    wire,
                    timeout,
                    serde_json::to_vec(&(endpoint, method)).unwrap(),
                    body,
                )
            });
        let result = frame.and_then(|f| {
            f.attribute(request, r.caller, peer);
            remote::send(peer, f)
        });
        r.args = None;
        if let Err(code) = result {
            finish(s, request, Err(code), signals);
        }
        return Ok(());
    }
    stream.configured = true;
    let caller = r.caller;
    queue(s, caller, Event { kind: 8, request }, signals);
    Ok(())
}

pub(super) fn stream_send(
    s: &mut State,
    request: u64,
    token: u64,
    signals: &mut Vec<Signal>,
) -> R<()> {
    if s.requests
        .get(&request)
        .is_some_and(|r| r.deadline.is_some_and(|d| d <= Instant::now()))
    {
        finish(s, request, Err(DEADLINE), signals);
        return Ok(());
    }
    let r = s.requests.get_mut(&request).ok_or(STREAM_CLOSED)?;
    if r.result.is_some() || !r.started {
        return Err(STREAM_CLOSED);
    }
    let stream = r.stream.as_mut().ok_or(MODE_MISMATCH)?;
    if stream.awaiting {
        return Err(PENDING);
    }
    let view = data::view(token).map_err(|e| e as u32)?;
    view.expect(FlexType::Map).map_err(|e| e as u32)?;
    #[cfg(all(unix, not(target_os = "ios")))]
    if let Some(RemoteRequest::Incoming { peer, wire }) = r.remote {
        let frame = Frame::payload(
            remote::STREAM_DATA,
            wire,
            0,
            Vec::new(),
            crate::data::inline(&view).map_err(|e| e as u32)?,
        )?;
        frame.attribute(request, r.target, peer);
        remote::send(peer, frame)?;
        stream.awaiting = true;
        stream.count += 1;
        return Ok(());
    }
    stream.awaiting = true;
    stream.pending = Some(view);
    stream.count += 1;
    let caller = r.caller;
    queue(s, caller, Event { kind: 5, request }, signals);
    Ok(())
}

pub(super) fn stream_accept(s: &mut State, request: u64, signals: &mut Vec<Signal>) -> R<()> {
    let r = s.requests.get_mut(&request).ok_or(STREAM_CLOSED)?;
    if r.result.is_some() {
        return Err(STREAM_CLOSED);
    }
    let stream = r.stream.as_mut().ok_or(MODE_MISMATCH)?;
    if !stream.awaiting || stream.pending.is_some() {
        return Err(1);
    }
    stream.awaiting = false;
    #[cfg(all(unix, not(target_os = "ios")))]
    if let Some(RemoteRequest::Outgoing { peer, wire, .. }) = r.remote {
        if let Err(code) = remote::send(peer, Frame::control(remote::STREAM_ACCEPTED, wire, 0)) {
            finish(s, request, Err(code), signals);
        }
        return Ok(());
    }
    let target = r.target;
    queue(s, target, Event { kind: 6, request }, signals);
    Ok(())
}

#[cfg(all(unix, not(target_os = "ios")))]
pub(super) fn receive_stream(
    s: &mut State,
    peer: u64,
    f: Frame,
    signals: &mut Vec<Signal>,
) -> R<()> {
    if f.id == 0 || f.aux != 0 || !f.meta.is_empty() {
        return Err(9);
    }
    if f.kind != remote::STREAM_DATA && (!f.body.is_empty() || f.view.is_some()) {
        return Err(9);
    }
    let incoming = matches!(f.kind, remote::STREAM_START | remote::STREAM_ACCEPTED);
    let token = if incoming {
        s.incoming.get(&(peer, f.id)).copied()
    } else {
        s.requests.iter().find(|(_,r)| matches!(r.remote, Some(RemoteRequest::Outgoing { peer:p, wire, .. }) if p==peer && wire==f.id)).map(|(id,_)| *id)
    };
    let Some(token) = token else {
        return Ok(());
    }; // A terminal/cancel race may discard a late frame.
    let r = s.requests.get_mut(&token).unwrap();
    if r.result.is_some() {
        return Ok(());
    }
    let stream = r.stream.as_mut().ok_or(9u32)?;
    match f.kind {
        remote::STREAM_READY => {
            if stream.configured {
                return Err(9);
            }
            stream.configured = true;
            let caller = r.caller;
            queue(
                s,
                caller,
                Event {
                    kind: 8,
                    request: token,
                },
                signals,
            );
        }
        remote::STREAM_START => {
            if r.started {
                return Err(9);
            }
            r.started = true;
            let target = r.target;
            queue(
                s,
                target,
                Event {
                    kind: 4,
                    request: token,
                },
                signals,
            );
        }
        remote::STREAM_DATA => {
            if !r.started || stream.awaiting {
                return Err(9);
            }
            let view = f.into_view()?;
            view.expect(FlexType::Map).map_err(|e| e as u32)?;
            if let Some(ticket) = view.owner.storage.ticket() {
                crate::memory::attribute(ticket, token, r.caller, peer);
            }
            stream.pending = Some(view);
            stream.awaiting = true;
            stream.count += 1;
            let caller = r.caller;
            queue(
                s,
                caller,
                Event {
                    kind: 5,
                    request: token,
                },
                signals,
            );
        }
        remote::STREAM_ACCEPTED => {
            if !stream.awaiting {
                return Err(9);
            }
            stream.awaiting = false;
            let target = r.target;
            queue(
                s,
                target,
                Event {
                    kind: 6,
                    request: token,
                },
                signals,
            );
        }
        remote::STREAM_END => {
            let empty = crate::data::build_map(Default::default(), |_| Ok(()))
                .map_err(|e| e as u32)?
                .0;
            finish(s, token, Ok(empty), signals);
        }
        _ => return Err(9),
    }
    Ok(())
}

#[cfg(all(test, unix, not(target_os = "ios")))]
mod tests {
    use super::*;

    fn state(incoming: bool) -> State {
        let mut s = State::default();
        s.requests.insert(
            1,
            Request {
                stream: Some(StreamState::default()),
                created_us: 0,
                caller: 10,
                target: 20,
                registration: 0,
                args: None,
                method: "stream".into(),
                started: false,
                deadline: None,
                result: None,
                error_details: None,
                remote: Some(if incoming {
                    RemoteRequest::Incoming { peer: 2, wire: 3 }
                } else {
                    RemoteRequest::Outgoing {
                        peer: 2,
                        endpoint: "test".into(),
                        wire: 3,
                    }
                }),
            },
        );
        if incoming {
            s.incoming.insert((2, 3), 1);
        }
        s
    }

    fn payload() -> Frame {
        let map = crate::data::build_map(Default::default(), |m| m.put_int64("n", 42))
            .unwrap()
            .0;
        Frame::payload(
            remote::STREAM_DATA,
            3,
            0,
            vec![],
            crate::data::inline(&map).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn strict_stream_frames_and_single_handoff() {
        let mut s = state(false);
        let mut signals = vec![];
        for kind in [
            remote::STREAM_READY,
            remote::STREAM_START,
            remote::STREAM_ACCEPTED,
            remote::STREAM_END,
        ] {
            let mut bad = Frame::control(kind, 3, 1);
            assert_eq!(receive_stream(&mut s, 2, bad, &mut signals), Err(9));
            bad = Frame::control(kind, 3, 0);
            bad.body.push(0);
            assert_eq!(receive_stream(&mut s, 2, bad, &mut signals), Err(9));
        }
        assert_eq!(receive_stream(&mut s, 2, payload(), &mut signals), Err(9)); // before start
        assert_eq!(
            receive_stream(
                &mut s,
                2,
                Frame::control(remote::STREAM_READY, 3, 0),
                &mut signals
            ),
            Ok(())
        );
        assert_eq!(
            receive_stream(
                &mut s,
                2,
                Frame::control(remote::STREAM_READY, 3, 0),
                &mut signals
            ),
            Err(9)
        );
        s.requests.get_mut(&1).unwrap().started = true;
        receive_stream(&mut s, 2, payload(), &mut signals).unwrap();
        assert_eq!(receive_stream(&mut s, 2, payload(), &mut signals), Err(9)); // no Rust backlog
        assert_eq!(s.requests[&1].stream.as_ref().unwrap().count, 1);
        s.requests
            .get_mut(&1)
            .unwrap()
            .stream
            .as_mut()
            .unwrap()
            .pending = None;
        // A foreign peer cannot address this request with its own wire number.
        receive_stream(
            &mut s,
            99,
            Frame::control(remote::STREAM_END, 3, 0),
            &mut signals,
        )
        .unwrap();
        assert!(s.requests[&1].result.is_none());
        receive_stream(
            &mut s,
            2,
            Frame::control(remote::STREAM_END, 3, 0),
            &mut signals,
        )
        .unwrap();
        assert!(s.requests[&1].result.as_ref().unwrap().is_ok());
        receive_stream(&mut s, 2, payload(), &mut signals).unwrap(); // late data discarded after terminal
    }

    #[test]
    fn accepted_and_start_are_directional_and_once() {
        let mut s = state(true);
        let mut signals = vec![];
        assert_eq!(
            receive_stream(
                &mut s,
                2,
                Frame::control(remote::STREAM_ACCEPTED, 3, 0),
                &mut signals
            ),
            Err(9)
        );
        receive_stream(
            &mut s,
            2,
            Frame::control(remote::STREAM_START, 3, 0),
            &mut signals,
        )
        .unwrap();
        assert_eq!(
            receive_stream(
                &mut s,
                2,
                Frame::control(remote::STREAM_START, 3, 0),
                &mut signals
            ),
            Err(9)
        );
        s.requests
            .get_mut(&1)
            .unwrap()
            .stream
            .as_mut()
            .unwrap()
            .awaiting = true;
        receive_stream(
            &mut s,
            2,
            Frame::control(remote::STREAM_ACCEPTED, 3, 0),
            &mut signals,
        )
        .unwrap();
        assert!(!s.requests[&1].stream.as_ref().unwrap().awaiting);
        assert_eq!(
            receive_stream(
                &mut s,
                2,
                Frame::control(remote::STREAM_ACCEPTED, 3, 0),
                &mut signals
            ),
            Err(9)
        );
    }
}
