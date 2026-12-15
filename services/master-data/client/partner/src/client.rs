use crate::{
    BROWSE_PATH, Browse, BrowsePage, EditPartner, Partner, REGISTER_PATH, RegisterPartner,
    partner_path,
};
use erp4us_owner_http::{self as http, ExchangeError, ScopedTransport};
use serde::{Serialize, de::DeserializeOwned};
use std::fmt;
use uuid::Uuid;

pub use erp4us_owner_http::{Response, Scope};

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Method {
    Get,
    Post,
}

pub type Request = http::Request<Method>;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum OwnerError {
    MalformedRequest,
    Unauthorized,
    Forbidden,
    NotFound,
    /// The v1 problem body has no machine-readable conflict reason.
    Conflict,
    PayloadTooLarge,
    UnsupportedMediaType,
    Validation,
    Internal,
    Unavailable,
    UnexpectedStatus(u16),
}

impl OwnerError {
    pub fn from_status(status: u16) -> Self {
        match status {
            400 => Self::MalformedRequest,
            401 => Self::Unauthorized,
            403 => Self::Forbidden,
            404 => Self::NotFound,
            409 => Self::Conflict,
            413 => Self::PayloadTooLarge,
            415 => Self::UnsupportedMediaType,
            422 => Self::Validation,
            500 => Self::Internal,
            503 => Self::Unavailable,
            _ => Self::UnexpectedStatus(status),
        }
    }
}

#[non_exhaustive]
pub enum ClientError<E> {
    Owner(OwnerError),
    Transport(E),
    Encode,
    InvalidResponse,
    InvalidPosition,
    ScopeMismatch,
}

impl<E> fmt::Display for ClientError<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Avoid including response contents or adapter errors (which may contain secrets).
        match self {
            Self::Owner(error) => write!(formatter, "partner owner: {error:?}"),
            Self::Transport(_) => formatter.write_str("partner transport failed"),
            Self::Encode => formatter.write_str("could not encode partner request"),
            Self::InvalidResponse => formatter.write_str("invalid partner owner response"),
            Self::InvalidPosition => formatter.write_str("invalid partner catalog position"),
            Self::ScopeMismatch => formatter.write_str("partner operation has a different scope"),
        }
    }
}

impl<E> fmt::Debug for ClientError<E> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, formatter)
    }
}

impl<E> std::error::Error for ClientError<E> {}

/// One authorized adapter bound to one scope. The adapter supplies the bearer
/// identity, URL-encodes query parameters and sends POST bodies as JSON. It must
/// enforce deadlines and avoid redirects or automatic write retries.
pub struct Client<T> {
    scope: Scope,
    send: T,
}

#[derive(Debug)]
pub struct Page {
    pub items: Vec<Partner>,
    pub next: Option<Browse>,
}

#[derive(Debug)]
pub struct Registration {
    pub partner: Partner,
    pub location: String,
}

impl Client<()> {
    /// Borrow an existing scoped adapter. The client uses its selected scope.
    pub fn with_transport<T, E>(
        transport: &mut ScopedTransport<T>,
    ) -> Client<impl FnMut(Scope, Request) -> Result<Response, E>>
    where
        T: FnMut(Scope, http::Request) -> Result<Response, E>,
    {
        Client::new(transport.scope(), move |_, request: Request| {
            let method = match request.method {
                Method::Get => http::Method::Get,
                Method::Post => http::Method::Post,
            };
            transport.send(request.with_method(method))
        })
    }
}

impl<T, E> Client<T>
where
    T: FnMut(Scope, Request) -> Result<Response, E>,
{
    pub fn new(scope: Scope, send: T) -> Self {
        Self { scope, send }
    }

    pub fn browse(&mut self, browse: &Browse) -> Result<Page, ClientError<E>> {
        if browse
            .continuation_scope
            .is_some_and(|scope| scope != self.scope)
        {
            return Err(ClientError::ScopeMismatch);
        }
        let response = self.get(BROWSE_PATH.into(), Some(browse))?;
        let page: BrowsePage = self.decode(response)?;
        for partner in &page.items {
            self.check_partner(partner)?;
        }
        let next = browse
            .next(&page)
            .map_err(|_| ClientError::InvalidPosition)?;
        Ok(Page {
            items: page.items,
            next,
        })
    }

    pub fn detail(&mut self, id: Uuid) -> Result<Partner, ClientError<E>> {
        let response = self.get(partner_path(id), None::<&()>)?;
        let partner: Partner = self.decode(response)?;
        self.check_partner(&partner)?;
        if partner.id != id {
            return Err(ClientError::InvalidResponse);
        }
        Ok(partner)
    }

    pub fn register(&mut self, command: &RegisterPartner) -> Result<Registration, ClientError<E>> {
        let mut response = self.post(REGISTER_PATH.into(), command, 201)?;
        let location = response
            .location
            .take()
            .ok_or(ClientError::InvalidResponse)?;
        let partner: Partner = self.decode(response)?;
        self.check_partner(&partner)?;
        // Never follow an arbitrary Location using the caller's credentials.
        if location != partner_path(partner.id) {
            return Err(ClientError::InvalidResponse);
        }
        Ok(Registration { partner, location })
    }

    /// A successful response is 204 without a record. Read back before another
    /// edit, also after a conflict or an uncertain result. No automatic retry.
    pub fn edit(&mut self, command: &EditPartner) -> Result<(), ClientError<E>> {
        if command.scope != self.scope {
            return Err(ClientError::ScopeMismatch);
        }
        self.post(command.path(), command, 204)?;
        Ok(())
    }

    fn get(
        &mut self,
        path: String,
        query: Option<&impl Serialize>,
    ) -> Result<Response, ClientError<E>> {
        let request = http::Request::encode(http::Method::Get, path, query)
            .map_err(|_| ClientError::Encode)?;
        self.exchange(request.with_method(Method::Get), 200)
    }

    fn post(
        &mut self,
        path: String,
        body: &impl Serialize,
        status: u16,
    ) -> Result<Response, ClientError<E>> {
        let request = http::Request::encode(http::Method::Post, path, Some(body))
            .map_err(|_| ClientError::Encode)?;
        self.exchange(request.with_method(Method::Post), status)
    }

    fn exchange(&mut self, request: Request, status: u16) -> Result<Response, ClientError<E>> {
        http::exchange(|| (self.send)(self.scope, request), &[status]).map_err(
            |error| match error {
                ExchangeError::Transport(error) => ClientError::Transport(error),
                ExchangeError::Status(status) => {
                    ClientError::Owner(OwnerError::from_status(status))
                }
            },
        )
    }

    fn decode<R: DeserializeOwned>(&self, response: Response) -> Result<R, ClientError<E>> {
        response.decode().map_err(|_| ClientError::InvalidResponse)
    }

    fn check_partner(&self, partner: &Partner) -> Result<(), ClientError<E>> {
        if partner.scope() != self.scope {
            return Err(ClientError::ScopeMismatch);
        }
        if partner.schema_version != 1 || partner.revision == 0 {
            return Err(ClientError::InvalidResponse);
        }
        Ok(())
    }
}
