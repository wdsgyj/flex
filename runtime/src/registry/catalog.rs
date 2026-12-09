use std::collections::{BTreeMap, BTreeSet};

use super::*;

pub(super) struct Catalog {
    phase: Phase,
    pub(super) epoch: [u8; 16],
    next_session: u64,
    next_endpoint: u64,
    sessions: BTreeMap<u64, BTreeSet<String>>,
    pids: BTreeMap<u64, Option<u32>>,
    endpoints: BTreeMap<String, (u64, Endpoint)>,
    limits: (usize, usize, usize),
    routes: BTreeMap<String, RpcRoute>,
}

impl Catalog {
    pub fn new(config: &RegistryConfig) -> Result<Self> {
        let mut epoch = [0; 16];
        getrandom::getrandom(&mut epoch)
            .map_err(|_| RegistryError::new(ErrorCode::Internal, "epoch generation failed"))?;
        Ok(Self {
            phase: Phase::Ready,
            epoch,
            next_session: 1,
            next_endpoint: 1,
            sessions: BTreeMap::new(),
            pids: BTreeMap::new(),
            endpoints: BTreeMap::new(),
            routes: BTreeMap::new(),
            limits: (
                config.max_sessions,
                config.max_endpoints,
                config.max_endpoints_per_session,
            ),
        })
    }

    fn ready(&self) -> Result<()> {
        if self.phase == Phase::Ready {
            Ok(())
        } else {
            Err(RegistryError::new(
                ErrorCode::ShuttingDown,
                "registry is not accepting operations",
            ))
        }
    }

    fn session(&self, id: u64) -> Result<()> {
        self.ready()?;
        if self.sessions.contains_key(&id) {
            Ok(())
        } else {
            Err(RegistryError::new(
                ErrorCode::RegistryUnavailable,
                "registry session has ended",
            ))
        }
    }

    pub fn open_session(&mut self) -> Result<u64> {
        self.ready()?;
        if self.sessions.len() >= self.limits.0 {
            return Err(exhausted());
        }
        let id = self.next_session;
        self.next_session = id.checked_add(1).ok_or_else(exhausted)?;
        self.sessions.insert(id, BTreeSet::new());
        self.pids.insert(id, Some(std::process::id()));
        Ok(id)
    }

    #[cfg(all(unix, not(target_os = "ios")))]
    pub fn peer_pid(&mut self, id: u64, pid: Option<u32>) {
        self.pids.insert(id, pid);
    }

    pub fn register(&mut self, session: u64, name: &str) -> Result<Endpoint> {
        self.session(session)?;
        validate_name(name)?;
        if self.endpoints.contains_key(name) {
            return Err(RegistryError::new(
                ErrorCode::DuplicateService,
                "endpoint name is already registered",
            ));
        }
        if self.endpoints.len() >= self.limits.1 || self.sessions[&session].len() >= self.limits.2 {
            return Err(exhausted());
        }
        let sequence = self.next_endpoint;
        self.next_endpoint = sequence.checked_add(1).ok_or_else(exhausted)?;
        let endpoint = Endpoint {
            name: name.into(),
            id: EndpointId {
                epoch: self.epoch,
                sequence,
            },
        };
        self.endpoints
            .insert(name.into(), (session, endpoint.clone()));
        self.sessions.get_mut(&session).unwrap().insert(name.into());
        Ok(endpoint)
    }

    pub fn lookup(&self, session: u64, name: &str) -> Result<Endpoint> {
        self.session(session)?;
        validate_name(name)?;
        self.endpoints
            .get(name)
            .map(|(_, endpoint)| endpoint.clone())
            .ok_or_else(|| {
                RegistryError::new(ErrorCode::ServiceNotFound, "endpoint is not registered")
            })
    }

    pub fn set_rpc_route(
        &mut self,
        session: u64,
        endpoint: &Endpoint,
        route: RpcRoute,
    ) -> Result<()> {
        self.session(session)?;
        match self.endpoints.get(&endpoint.name) {
            Some((owner, actual)) if *owner == session && actual.id == endpoint.id => {}
            _ => {
                return Err(RegistryError::new(
                    ErrorCode::EndpointGone,
                    "endpoint owner mismatch",
                ));
            }
        }
        if route.address.is_empty()
            || route.address.len()
                >= unsafe { std::mem::zeroed::<libc::sockaddr_un>() }
                    .sun_path
                    .len()
            || route.address.contains('\0')
        {
            return Err(RegistryError::new(
                ErrorCode::InvalidConfig,
                "invalid RPC route",
            ));
        }
        if self.routes.contains_key(&endpoint.name) {
            return Err(RegistryError::new(
                ErrorCode::ConfigurationConflict,
                "RPC route already published",
            ));
        }
        self.routes.insert(endpoint.name.clone(), route);
        Ok(())
    }

    pub fn lookup_rpc(&self, session: u64, name: &str) -> Result<(Endpoint, RpcRoute)> {
        let endpoint = self.lookup(session, name)?;
        let route = self.routes.get(name).cloned().ok_or_else(|| {
            RegistryError::new(
                ErrorCode::RegistryUnavailable,
                "endpoint RPC route is not ready",
            )
        })?;
        Ok((endpoint, route))
    }

    #[cfg(all(unix, not(target_os = "ios")))]
    pub fn published(&self, session: u64) -> Vec<PublishedEndpoint> {
        self.endpoints
            .values()
            .filter(|(owner, _)| *owner == session)
            .map(|(_, endpoint)| PublishedEndpoint {
                endpoint: endpoint.clone(),
                route: self.routes.get(&endpoint.name).cloned(),
            })
            .collect()
    }

    #[cfg(all(unix, not(target_os = "ios")))]
    pub fn publish_batch(&mut self, session: u64, entries: Vec<PublishedEndpoint>) -> Result<()> {
        self.session(session)?;
        if entries.len() > self.limits.1.saturating_sub(self.endpoints.len())
            || entries.len() > self.limits.2.saturating_sub(self.sessions[&session].len())
        {
            return Err(exhausted());
        }
        let mut names = BTreeSet::new();
        for e in &entries {
            validate_name(&e.endpoint.name)?;
            if !names.insert(&e.endpoint.name) || self.endpoints.contains_key(&e.endpoint.name) {
                return Err(RegistryError::new(
                    ErrorCode::DuplicateService,
                    "endpoint name is already registered",
                ));
            }
            if e.endpoint.id.sequence == 0
                || e.route.as_ref().is_some_and(|r| {
                    r.address.is_empty()
                        || r.address.contains('\0')
                        || r.address.len()
                            >= unsafe { std::mem::zeroed::<libc::sockaddr_un>() }
                                .sun_path
                                .len()
                })
            {
                return Err(RegistryError::new(
                    ErrorCode::InvalidConfig,
                    "invalid publication identity or route",
                ));
            }
        }
        for e in entries {
            let name = e.endpoint.name.clone();
            self.sessions
                .get_mut(&session)
                .unwrap()
                .insert(name.clone());
            if let Some(route) = e.route {
                self.routes.insert(name.clone(), route);
            }
            self.endpoints.insert(name, (session, e.endpoint));
        }
        Ok(())
    }

    pub fn unregister(&mut self, session: u64, endpoint: &Endpoint) -> Result<()> {
        self.session(session)?;
        match self.endpoints.get(&endpoint.name) {
            Some((owner, actual)) if *owner == session && actual.id == endpoint.id => {}
            _ => {
                return Err(RegistryError::new(
                    ErrorCode::EndpointGone,
                    "registration does not belong to this session or has ended",
                ));
            }
        }
        self.endpoints.remove(&endpoint.name);
        self.routes.remove(&endpoint.name);
        self.sessions
            .get_mut(&session)
            .unwrap()
            .remove(&endpoint.name);
        Ok(())
    }

    pub fn close_session(&mut self, id: u64) {
        self.pids.remove(&id);
        if let Some(names) = self.sessions.remove(&id) {
            for name in names {
                self.endpoints.remove(&name);
                self.routes.remove(&name);
            }
        }
    }

    pub fn drain(&mut self) {
        if self.phase == Phase::Ready {
            self.phase = Phase::Draining;
        }
    }

    pub fn stop(&mut self) {
        self.phase = Phase::Stopped;
        self.endpoints.clear();
        self.routes.clear();
        self.sessions.clear();
        self.pids.clear();
    }

    pub fn snapshot(&self) -> RegistrySnapshot {
        RegistrySnapshot {
            phase: self.phase,
            epoch: self.epoch,
            sessions: self.sessions.len(),
            session_ids: self.sessions.keys().copied().collect(),
            session_pids: self.pids.clone(),
            endpoints: self.endpoints.values().map(|(_, e)| e.clone()).collect(),
            ownership: self
                .endpoints
                .iter()
                .map(|(name, (owner, _))| (name.clone(), *owner))
                .collect(),
        }
    }
}

fn exhausted() -> RegistryError {
    RegistryError::new(ErrorCode::ResourceExhausted, "registry capacity exhausted")
}
