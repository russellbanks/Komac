use std::{fmt, ops::Deref, str::FromStr};

use winget_types::{
    installer::Architecture,
    url::{HttpUrl, HttpUrlError},
};

#[derive(Clone, Debug, Eq, PartialEq, PartialOrd, Ord, Hash)]
pub struct Url {
    inner: HttpUrl,
    override_architecture: Option<Architecture>,
}

impl Url {
    #[inline]
    pub const fn override_architecture(&self) -> Option<Architecture> {
        self.override_architecture
    }

    #[inline]
    pub const fn inner(&self) -> &HttpUrl {
        &self.inner
    }

    #[inline]
    pub const fn inner_mut(&mut self) -> &mut HttpUrl {
        &mut self.inner
    }

    #[inline]
    pub fn into_inner(self) -> HttpUrl {
        self.inner
    }
}

impl Deref for Url {
    type Target = HttpUrl;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl fmt::Display for Url {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner().fmt(f)
    }
}

impl FromStr for Url {
    type Err = HttpUrlError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (url, architecture) = s.rsplit_once('|').unwrap_or((s, ""));

        Ok(Self {
            inner: url.parse()?,
            override_architecture: architecture.parse().ok(),
        })
    }
}

impl From<HttpUrl> for Url {
    fn from(url: HttpUrl) -> Self {
        Self {
            inner: url,
            override_architecture: None,
        }
    }
}

impl TryFrom<url::Url> for Url {
    type Error = HttpUrlError;

    fn try_from(url: url::Url) -> Result<Self, Self::Error> {
        HttpUrl::try_from(url).map(Self::from)
    }
}
