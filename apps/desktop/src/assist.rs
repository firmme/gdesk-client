use super::*;
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use rand::{Rng, rngs::OsRng};

pub fn machine(id: &str) -> String {
    blake3::hash(id.as_bytes()).to_hex()[..12].to_ascii_uppercase()
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct Config {
    enabled: bool,
    fixed: Option<String>,
}
#[derive(Default)]
pub struct Access {
    config: Config,
    temporary: String,
    issued: Option<Instant>,
    failures: Vec<Instant>,
}
impl Access {
    pub fn load() -> Self {
        let config = std::fs::read(identity::home().join("assistance.json"))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            config,
            ..Default::default()
        }
    }
    pub fn enabled(&self) -> bool {
        self.config.enabled
    }
    pub fn fixed(&self) -> bool {
        self.config.fixed.is_some()
    }
    pub fn configure(&mut self, enabled: bool, new_code: Option<&str>) -> Result<()> {
        let fixed = match new_code {
            None => self.config.fixed.clone(),
            Some("") => None,
            Some(code) => {
                anyhow::ensure!(
                    (8..=64).contains(&code.len()) && code.bytes().all(|x| x.is_ascii_graphic()),
                    "请输入 8 至 64 位字母、数字或英文符号"
                );
                Some(
                    Argon2::default()
                        .hash_password(code.as_bytes(), &SaltString::generate(&mut OsRng))
                        .map_err(|_| anyhow::anyhow!("无法设置验证码"))?
                        .to_string(),
                )
            }
        };
        let config = Config { enabled, fixed };
        preferences::save("assistance.json", &config)?;
        self.config = config;
        self.issued = None;
        self.temporary.clear();
        Ok(())
    }
    pub fn rotate(&mut self) {
        self.issued = Some(Instant::now());
        loop {
            let next = format!("{:08}", OsRng.gen_range(0..100_000_000u32));
            if next != self.temporary {
                self.temporary = next;
                break;
            }
        }
    }
    pub fn current(&mut self) -> (&str, u64) {
        if self.issued.is_none_or(|t| t.elapsed().as_secs() >= 300) {
            self.rotate();
        }
        (
            &self.temporary,
            300u64.saturating_sub(self.issued.unwrap().elapsed().as_secs()),
        )
    }
    fn verify(&mut self, code: &[u8]) -> Result<bool> {
        anyhow::ensure!(self.enabled(), "远程协助已关闭");
        if code.is_empty() {
            return Ok(false);
        }
        self.failures.retain(|t| t.elapsed().as_secs() < 60);
        anyhow::ensure!(self.failures.len() < 5, "协助验证频繁");
        let valid = if let Some(hash) = &self.config.fixed {
            PasswordHash::new(hash)
                .is_ok_and(|h| Argon2::default().verify_password(code, &h).is_ok())
        } else {
            blake3::hash(self.current().0.as_bytes()) == blake3::hash(code)
        };
        if !valid {
            self.failures.push(Instant::now());
            anyhow::bail!("协助验证码错误")
        }
        if !self.fixed() {
            self.rotate()
        }
        Ok(true)
    }
}

// A dedicated stream on the authenticated QUIC connection keeps codes out of signaling.
pub async fn exchange(
    c: &quinn::Connection,
    caller: bool,
    code: Option<String>,
    state: &Shared,
) -> Result<bool> {
    timeout(Duration::from_secs(6), async {
        if caller {
            let code = code.ok_or_else(|| anyhow::anyhow!("协助请求已失效"))?;
            let mut tx = c.open_uni().await?;
            tx.write_all(code.as_bytes()).await?;
            tx.finish()?;
            return Ok(false);
        }
        let bytes = c.accept_uni().await?.read_to_end(64).await?;
        let fixed_hash = {
            let mut m = state.lock().unwrap();
            let a = &mut m.assist;
            anyhow::ensure!(a.enabled(), "远程协助已关闭");
            if bytes.is_empty() {
                return Ok(false);
            }
            a.failures.retain(|t| t.elapsed().as_secs() < 60);
            anyhow::ensure!(a.failures.len() < 5, "协助验证频繁");
            if let Some(hash) = a.config.fixed.clone() {
                Some(hash)
            } else {
                let valid = blake3::hash(a.current().0.as_bytes()) == blake3::hash(&bytes);
                if !valid {
                    a.failures.push(Instant::now());
                    anyhow::bail!("协助验证码错误");
                }
                a.rotate();
                return Ok(true);
            }
        };
        if let Some(hash) = fixed_hash {
            let valid = tokio::task::spawn_blocking(move || {
                PasswordHash::new(&hash)
                    .is_ok_and(|h| Argon2::default().verify_password(&bytes, &h).is_ok())
            })
            .await?;
            if !valid {
                state.lock().unwrap().assist.failures.push(Instant::now());
                anyhow::bail!("协助验证码错误");
            }
            return Ok(true);
        }
        Ok(false)
    })
    .await?
}
#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn code_stream_and_empty_prompt() -> Result<()> {
        let (_a, _b, c, d) = crate::tests::pair().await?;
        let state = Shared::default();
        let code = {
            let mut m = state.lock().unwrap();
            m.assist.config.enabled = true;
            m.assist.current().0.to_string()
        };
        for (input, verified) in [(String::new(), false), (code.clone(), true)] {
            let (sent, result) = tokio::join!(
                exchange(&c, true, Some(input), &state),
                exchange(&d, false, None, &state)
            );
            sent?;
            assert_eq!(result?, verified);
        }
        assert!(
            state
                .lock()
                .unwrap()
                .assist
                .verify(code.as_bytes())
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn fixed_code_survives_rotation() {
        let mut a = Access::default();
        a.config.enabled = true;
        a.config.fixed = Some(
            Argon2::default()
                .hash_password(b"example-code", &SaltString::generate(&mut OsRng))
                .unwrap()
                .to_string(),
        );
        assert!(a.verify(b"wrong").is_err());
        a.rotate();
        assert!(a.verify(b"example-code").unwrap());
        assert!(!a.verify(b"").unwrap());
    }

    #[test]
    fn access_requires_opt_in_and_rotates() {
        let mut a = Access::default();
        assert!(a.verify(b"").is_err());
        a.config.enabled = true;
        assert!(!a.verify(b"").unwrap());
        let code = a.current().0.to_owned();
        assert!(a.verify(code.as_bytes()).unwrap());
        assert_ne!(code, a.current().0);
        for _ in 0..5 {
            assert!(a.verify(b"wrong").is_err())
        }
        let code = a.current().0.to_owned();
        assert!(a.verify(code.as_bytes()).is_err());
    }
}
