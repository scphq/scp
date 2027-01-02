use crate::{Error, descriptor::valid_sid};

#[derive(Clone, Debug)]
pub struct Identity {
    pub sid: Vec<u8>,
    pub integrity: u32,
    pub elevated: bool,
    pub app_container: bool,
}

pub(crate) fn integrity(sid: &[u8]) -> Result<u32, Error> {
    let [1, 1, 0, 0, 0, 0, 0, 16, a, b, c, d] = sid else {
        return Err(Error::Identity);
    };
    Ok(u32::from_le_bytes([*a, *b, *c, *d]))
}

impl Identity {
    pub(crate) fn check(&self, own: Option<&Self>) -> Result<(), Error> {
        if !valid_sid(&self.sid) || own.is_some_and(|id| id.sid != self.sid) {
            return Err(Error::Identity);
        }
        let refused = |id: &Self| id.integrity != 0x2000 || id.elevated || id.app_container;
        if refused(self) || own.is_some_and(refused) {
            return Err(Error::MixedElevation);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integrity_sid() {
        for (sid, expected) in [
            (&[1, 1, 0, 0, 0, 0, 0, 16, 0, 32, 0, 0][..], Some(0x2000)),
            (&[1, 1, 0, 0, 0, 0, 0, 16, 1, 2, 3, 4], Some(0x04030201)),
            (&[1, 1, 0, 0, 0, 0, 0, 5, 0, 32, 0, 0], None),
            (&[1, 1, 0, 0, 0, 0, 0, 16, 0, 32, 0], None),
            (&[1, 2, 0, 0, 0, 0, 0, 16, 1, 0, 0, 0, 0, 32, 0, 0], None),
        ] {
            assert_eq!(integrity(sid).ok(), expected);
        }
    }

    #[test]
    fn own_and_peer() {
        let own = Identity {
            sid: vec![1, 1, 0, 0, 0, 0, 0, 5, 42, 0, 0, 0],
            integrity: 0x2000,
            elevated: false,
            app_container: false,
        };
        for expected in [None, Some(&own)] {
            assert!(own.check(expected).is_ok());
            for (integrity, elevated, app_container) in [
                (0x1000, false, false),
                (0x2100, false, false),
                (0x3000, false, false),
                (0x4000, false, false),
                (0x2000, true, false),
                (0x2000, false, true),
            ] {
                let id = Identity {
                    integrity,
                    elevated,
                    app_container,
                    ..own.clone()
                };
                assert!(matches!(id.check(expected), Err(Error::MixedElevation)));
            }
        }
        let mut other = own.clone();
        other.sid[8] += 1;
        other.elevated = true;
        assert!(matches!(other.check(Some(&own)), Err(Error::Identity)));
    }
}
