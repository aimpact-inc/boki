//! OS CSPRNG adapter implementing `rand_core 0.10` traits required by `byok-wire` and `p256`.

use core::convert::Infallible;

use p256::elliptic_curve::rand_core::{TryCryptoRng, TryRng};

/// Cryptographically secure RNG backed directly by `getrandom::fill`.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct OsRng;

impl TryRng for OsRng {
    type Error = Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Self::Error> {
        let mut bytes = [0u8; 4];
        self.try_fill_bytes(&mut bytes)?;
        Ok(u32::from_le_bytes(bytes))
    }

    fn try_next_u64(&mut self) -> Result<u64, Self::Error> {
        let mut bytes = [0u8; 8];
        self.try_fill_bytes(&mut bytes)?;
        Ok(u64::from_le_bytes(bytes))
    }

    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), Self::Error> {
        // An unavailable OS CSPRNG is unrecoverable for cryptographic pairing/sessions.
        #[allow(clippy::expect_used)]
        getrandom::fill(dest).expect("OS CSPRNG unavailable");
        Ok(())
    }
}

impl TryCryptoRng for OsRng {}
