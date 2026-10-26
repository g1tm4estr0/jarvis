// src/web/ssrf.rs
use std::collections::HashMap;
use std::future::Future;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, RwLock};

use hickory_resolver::config::{ResolverConfig, ResolverOpts};
use hickory_resolver::TokioAsyncResolver;
use ipnet::{Ipv4Net, Ipv6Net};
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use serde::{Deserialize, Serialize};
use url::{Host, Url};

use crate::web::types::WebError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SsrfBlockReason {
    UnsupportedScheme,
    CredentialsInUrl,
    MissingHost,
    ForbiddenPort(u16),
    ForbiddenHostname,
    LoopbackAddress,
    PrivateNetworkAddress,
    LinkLocalAddress,
    UnspecifiedAddress,
    MulticastOrBroadcastAddress,
    DocumentationOrReservedAddress,
    Ipv6UniqueLocalAddress,
    Ipv4MappedDisallowedAddress,
    DnsResolutionEmpty,
    DnsResolutionFailed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SsrfPolicy {
    pub allow_http: bool,
    pub allowed_ports: Vec<u16>,
    /// Используется ТОЛЬКО в изолированных интеграционных wiremock-тестах для проверки
    /// HTTP-механики (429, slow site, oversized body) на 127.0.0.1.
    /// В production всегда `false`.
    pub allow_loopback_for_tests: bool,
}

impl SsrfPolicy {
    pub fn strict_public(allow_http: bool, allowed_ports: Vec<u16>) -> Self {
        Self {
            allow_http,
            allowed_ports,
            allow_loopback_for_tests: false,
        }
    }

    pub fn validate_url_syntax(&self, raw_url: &str) -> Result<Url, (SsrfBlockReason, String)> {
        let parsed = Url::parse(raw_url.trim()).map_err(|e| {
            (
                SsrfBlockReason::UnsupportedScheme,
                format!("невалидный URL: {e}"),
            )
        })?;
        self.validate_parsed_url(&parsed)?;
        Ok(parsed)
    }

    pub fn validate_parsed_url(&self, url: &Url) -> Result<u16, (SsrfBlockReason, String)> {
        match url.scheme() {
            "https" => {}
            "http" if self.allow_http => {}
            other => {
                return Err((
                    SsrfBlockReason::UnsupportedScheme,
                    format!("схема '{other}' запрещена политикой SSRF"),
                ));
            }
        }

        if !url.username().is_empty() || url.password().is_some() {
            return Err((
                SsrfBlockReason::CredentialsInUrl,
                "URL с учётными данными (username/password) запрещены".to_string(),
            ));
        }

        let Some(host) = url.host() else {
            return Err((
                SsrfBlockReason::MissingHost,
                "в URL отсутствует host".to_string(),
            ));
        };

        let port = url.port_or_known_default().ok_or_else(|| {
            (
                SsrfBlockReason::UnsupportedScheme,
                "не удалось определить порт для схемы".to_string(),
            )
        })?;

        if !self.allowed_ports.contains(&port) {
            return Err((
                SsrfBlockReason::ForbiddenPort(port),
                format!("порт {port} не входит в список разрешённых"),
            ));
        }

        match host {
            Host::Domain(domain) => {
                let lower = domain.trim_end_matches('.').to_ascii_lowercase();
                if lower.is_empty()
                    || (!self.allow_loopback_for_tests
                        && (lower == "localhost"
                            || lower.ends_with(".localhost")
                            || lower.ends_with(".local")
                            || lower.ends_with(".internal")
                            || lower.ends_with(".home.arpa")
                            || lower == "metadata.google.internal"))
                {
                    return Err((
                        SsrfBlockReason::ForbiddenHostname,
                        format!("локальное или внутреннее доменное имя '{lower}' запрещено"),
                    ));
                }
            }
            Host::Ipv4(v4) => {
                self.validate_ip(IpAddr::V4(v4)).map_err(|reason| {
                    (
                        reason,
                        format!("IPv4-адрес {v4} запрещён политикой SSRF ({reason:?})"),
                    )
                })?;
            }
            Host::Ipv6(v6) => {
                self.validate_ip(IpAddr::V6(v6)).map_err(|reason| {
                    (
                        reason,
                        format!("IPv6-адрес {v6} запрещён политикой SSRF ({reason:?})"),
                    )
                })?;
            }
        }

        Ok(port)
    }

    pub fn validate_ip(&self, ip: IpAddr) -> Result<(), SsrfBlockReason> {
        match ip {
            IpAddr::V4(v4) => self.validate_ipv4(v4),
            IpAddr::V6(v6) => self.validate_ipv6(v6),
        }
    }

    fn validate_ipv4(&self, ip: Ipv4Addr) -> Result<(), SsrfBlockReason> {
        if ip.is_unspecified() {
            return Err(SsrfBlockReason::UnspecifiedAddress);
        }
        if ip.is_loopback() {
            if self.allow_loopback_for_tests {
                return Ok(());
            }
            return Err(SsrfBlockReason::LoopbackAddress);
        }
        if ip.is_private() {
            return Err(SsrfBlockReason::PrivateNetworkAddress);
        }
        if ip.is_link_local() {
            return Err(SsrfBlockReason::LinkLocalAddress);
        }
        if ip.is_multicast() || ip.is_broadcast() {
            return Err(SsrfBlockReason::MulticastOrBroadcastAddress);
        }

        // Дополнительные специальные диапазоны IANA (CGNAT, benchmark, documentation, reserved)
        let cgnat = Ipv4Net::new(Ipv4Addr::new(100, 64, 0, 0), 10).expect("valid CIDR");
        let this_net = Ipv4Net::new(Ipv4Addr::new(0, 0, 0, 0), 8).expect("valid CIDR");
        let doc1 = Ipv4Net::new(Ipv4Addr::new(192, 0, 2, 0), 24).expect("valid CIDR");
        let doc2 = Ipv4Net::new(Ipv4Addr::new(198, 51, 100, 0), 24).expect("valid CIDR");
        let doc3 = Ipv4Net::new(Ipv4Addr::new(203, 0, 113, 0), 24).expect("valid CIDR");
        let benchmark = Ipv4Net::new(Ipv4Addr::new(198, 18, 0, 0), 15).expect("valid CIDR");
        let reserved = Ipv4Net::new(Ipv4Addr::new(240, 0, 0, 0), 4).expect("valid CIDR");

        if cgnat.contains(&ip) {
            return Err(SsrfBlockReason::PrivateNetworkAddress);
        }
        if this_net.contains(&ip) {
            return Err(SsrfBlockReason::UnspecifiedAddress);
        }
        if doc1.contains(&ip)
            || doc2.contains(&ip)
            || doc3.contains(&ip)
            || benchmark.contains(&ip)
            || reserved.contains(&ip)
        {
            return Err(SsrfBlockReason::DocumentationOrReservedAddress);
        }

        Ok(())
    }

    fn validate_ipv6(&self, ip: Ipv6Addr) -> Result<(), SsrfBlockReason> {
        if ip.is_unspecified() {
            return Err(SsrfBlockReason::UnspecifiedAddress);
        }
        if ip.is_loopback() {
            if self.allow_loopback_for_tests {
                return Ok(());
            }
            return Err(SsrfBlockReason::LoopbackAddress);
        }
        if ip.is_multicast() {
            return Err(SsrfBlockReason::MulticastOrBroadcastAddress);
        }

        // Проверяем IPv4-mapped (::ffff:a.b.c.d) и IPv4-compatible адреса
        if let Some(mapped_v4) = ip.to_ipv4_mapped().or_else(|| ip.to_ipv4()) {
            if self.validate_ipv4(mapped_v4).is_err() {
                return Err(SsrfBlockReason::Ipv4MappedDisallowedAddress);
            }
            return Ok(());
        }

        let ula = Ipv6Net::new(Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0), 7).expect("valid CIDR");
        let link_local =
            Ipv6Net::new(Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0), 10).expect("valid CIDR");
        let site_local_deprecated =
            Ipv6Net::new(Ipv6Addr::new(0xfec0, 0, 0, 0, 0, 0, 0, 0), 10).expect("valid CIDR");
        let doc_v6 =
            Ipv6Net::new(Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 0, 0), 32).expect("valid CIDR");

        if ula.contains(&ip) || site_local_deprecated.contains(&ip) {
            return Err(SsrfBlockReason::Ipv6UniqueLocalAddress);
        }
        if link_local.contains(&ip) {
            return Err(SsrfBlockReason::LinkLocalAddress);
        }
        if doc_v6.contains(&ip) {
            return Err(SsrfBlockReason::DocumentationOrReservedAddress);
        }

        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedUrlTarget {
    pub canonical_url: Url,
    pub host: String,
    pub port: u16,
    pub verified_addrs: Vec<SocketAddr>,
}

pub trait HostDnsResolver: Send + Sync {
    fn resolve_host<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>, String>> + Send + 'a>>;
}

pub struct HickoryDnsResolver {
    inner: TokioAsyncResolver,
}

impl HickoryDnsResolver {
    pub fn new_system() -> Result<Self, WebError> {
        let resolver = TokioAsyncResolver::tokio_from_system_conf().unwrap_or_else(|_| {
            TokioAsyncResolver::tokio(ResolverConfig::default(), ResolverOpts::default())
        });
        Ok(Self { inner: resolver })
    }
}

impl HostDnsResolver for HickoryDnsResolver {
    fn resolve_host<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>, String>> + Send + 'a>> {
        Box::pin(async move {
            let lookup = self
                .inner
                .lookup_ip(host)
                .await
                .map_err(|e| format!("ошибка DNS-резолва '{host}': {e}"))?;
            let addrs: Vec<SocketAddr> = lookup.iter().map(|ip| SocketAddr::new(ip, port)).collect();
            Ok(addrs)
        })
    }
}

pub struct SsrfGuard {
    policy: SsrfPolicy,
    dns: Arc<dyn HostDnsResolver>,
}

impl SsrfGuard {
    pub fn new(policy: SsrfPolicy, dns: Arc<dyn HostDnsResolver>) -> Self {
        Self { policy, dns }
    }

    pub fn new_system(policy: SsrfPolicy) -> Result<Self, WebError> {
        let dns = Arc::new(HickoryDnsResolver::new_system()?);
        Ok(Self::new(policy, dns))
    }

    pub fn policy(&self) -> &SsrfPolicy {
        &self.policy
    }

    /// Выполняет полную проверку URL + DNS-разрешение ВСЕХ IP-адресов хоста.
    /// Если хотя бы один адрес из DNS-ответа запрещён политикой SSRF, блокируется весь целевой URL.
    pub async fn verify_url(&self, raw_url: &str) -> Result<VerifiedUrlTarget, WebError> {
        let mut parsed =
            self.policy
                .validate_url_syntax(raw_url)
                .map_err(|(_, reason)| WebError::SsrfBlocked {
                    url: raw_url.to_string(),
                    reason,
                })?;
        parsed.set_fragment(None);

        let port =
            self.policy
                .validate_parsed_url(&parsed)
                .map_err(|(_, reason)| WebError::SsrfBlocked {
                    url: raw_url.to_string(),
                    reason,
                })?;

        let host_obj = parsed.host().ok_or_else(|| WebError::SsrfBlocked {
            url: raw_url.to_string(),
            reason: "отсутствует host".to_string(),
        })?;
        let host_str = parsed.host_str().unwrap_or_default().to_string();

        let resolved_addrs = match host_obj {
            Host::Ipv4(v4) => {
                self.policy
                    .validate_ip(IpAddr::V4(v4))
                    .map_err(|r| WebError::SsrfBlocked {
                        url: raw_url.to_string(),
                        reason: format!("запрещённый IPv4 {v4} ({r:?})"),
                    })?;
                vec![SocketAddr::new(IpAddr::V4(v4), port)]
            }
            Host::Ipv6(v6) => {
                self.policy
                    .validate_ip(IpAddr::V6(v6))
                    .map_err(|r| WebError::SsrfBlocked {
                        url: raw_url.to_string(),
                        reason: format!("запрещённый IPv6 {v6} ({r:?})"),
                    })?;
                vec![SocketAddr::new(IpAddr::V6(v6), port)]
            }
            Host::Domain(domain) => {
                let addrs = self.dns.resolve_host(domain, port).await.map_err(|e| {
                    WebError::SsrfBlocked {
                        url: raw_url.to_string(),
                        reason: format!("{:?}: {e}", SsrfBlockReason::DnsResolutionFailed),
                    }
                })?;
                if addrs.is_empty() {
                    return Err(WebError::SsrfBlocked {
                        url: raw_url.to_string(),
                        reason: format!(
                            "{:?}: DNS вернул пустой список адресов для '{domain}'",
                            SsrfBlockReason::DnsResolutionEmpty
                        ),
                    });
                }
                for sock in &addrs {
                    self.policy.validate_ip(sock.ip()).map_err(|r| {
                        WebError::SsrfBlocked {
                            url: raw_url.to_string(),
                            reason: format!(
                                "DNS-ответ для '{domain}' содержит запрещённый IP {} ({r:?})",
                                sock.ip()
                            ),
                        }
                    })?;
                }
                addrs
            }
        };

        Ok(VerifiedUrlTarget {
            canonical_url: parsed,
            host: host_str,
            port,
            verified_addrs: resolved_addrs,
        })
    }
}

/// Кастомный `reqwest::dns::Resolve`, гарантирующий подключение только к тем IP-адресам,
/// которые прошли проверку `SsrfGuard` (защита от DNS rebinding / TOCTOU).
pub struct SsrfSafeReqwestResolver {
    guard: Arc<SsrfGuard>,
    pinned_targets: RwLock<HashMap<String, Vec<SocketAddr>>>,
}

impl SsrfSafeReqwestResolver {
    pub fn new(guard: Arc<SsrfGuard>) -> Self {
        Self {
            guard,
            pinned_targets: RwLock::new(HashMap::new()),
        }
    }

    pub fn register_verified_target(&self, target: &VerifiedUrlTarget) {
        let key = target.host.trim_end_matches('.').to_ascii_lowercase();
        if let Ok(mut map) = self.pinned_targets.write() {
            map.insert(key, target.verified_addrs.clone());
        }
    }
}

impl Resolve for SsrfSafeReqwestResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host_key = name.as_str().trim_end_matches('.').to_ascii_lowercase();
        if let Ok(map) = self.pinned_targets.read() {
            if let Some(pinned) = map.get(&host_key).cloned() {
                return Box::pin(async move {
                    let iter: Addrs = Box::new(pinned.into_iter());
                    Ok(iter)
                });
            }
        }

        let guard = self.guard.clone();
        Box::pin(async move {
            let synthetic_url = format!("https://{host_key}/");
            let verified = guard
                .verify_url(&synthetic_url)
                .await
                .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { Box::new(e) })?;
            let iter: Addrs = Box::new(verified.verified_addrs.into_iter());
            Ok(iter)
        })
    }
}