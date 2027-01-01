use crate::{ParseError, RunId};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Holder {
    pub pid: u32,
    pub created: u64,
    pub run: RunId,
}

impl Holder {
    /// Both the process ID and the creation FILETIME must be positive.
    pub fn encode(&self) -> String {
        format!("{}:{}:{}\n", self.pid, self.created, self.run)
    }

    pub fn parse(bytes: &[u8]) -> Result<Self, ParseError> {
        let invalid = ParseError::Holder;
        if bytes.len() > 66 {
            return Err(invalid);
        }
        let line = bytes.strip_suffix(b"\n").ok_or(invalid)?;
        let line = std::str::from_utf8(line).map_err(|_| invalid)?;
        let (pid, rest) = line.split_once(':').ok_or(invalid)?;
        let (created, run) = rest.split_once(':').ok_or(invalid)?;
        for number in [pid, created] {
            if !matches!(number.as_bytes(), [b'1'..=b'9', ..]) {
                return Err(invalid);
            }
        }
        Ok(Self {
            pid: pid.parse().map_err(|_| invalid)?,
            created: created.parse().map_err(|_| invalid)?,
            run: RunId::parse(run).map_err(|_| invalid)?,
        })
    }
}

pub fn encode_publication(run: &RunId) -> String {
    format!("{run}\n")
}

pub fn parse_publication(bytes: &[u8]) -> Result<RunId, ParseError> {
    let invalid = ParseError::Publication;
    if bytes.len() != 33 {
        return Err(invalid);
    }
    let run = bytes.strip_suffix(b"\n").ok_or(invalid)?;
    let run = std::str::from_utf8(run).map_err(|_| invalid)?;
    RunId::parse(run).map_err(|_| invalid)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_mutation(bytes: &[u8]) {
        if let Ok(holder) = Holder::parse(bytes) {
            assert_eq!(holder.encode().as_bytes(), bytes);
        }
    }

    #[test]
    fn accepted_mutations_are_canonical() {
        let record = b"4294967295:18446744073709551615:0123456789abcdef0123456789abcdef\n";
        assert_eq!(Holder::parse(record).unwrap().encode().as_bytes(), record);
        for i in 0..record.len() {
            let mut bytes = record.to_vec();
            for bit in 0..8 {
                bytes[i] = record[i] ^ (1 << bit);
                check_mutation(&bytes);
            }
            bytes.remove(i);
            check_mutation(&bytes);
        }
    }
}
