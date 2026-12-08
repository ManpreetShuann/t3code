//! Bounded offline framing. JSON payload validation belongs to each strict reader.
const MAGIC: &[u8; 5] = b"T3CB\x01";
pub const MAX_BUNDLE_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_BUNDLE_TRANSCRIPTS: usize = 4;
const FRAME_HEADER: usize = size_of::<u32>();
pub type DecodedBundle<'a> = (&'a [u8], Vec<&'a [u8]>);

/// Encodes the catalog followed by the transcript payloads, preserving every byte.
pub fn encode(catalog: &[u8], transcripts: &[&[u8]]) -> Result<Vec<u8>, &'static str> {
    if !(1..=MAX_BUNDLE_TRANSCRIPTS).contains(&transcripts.len()) {
        return Err("invalid bundle transcript count");
    }
    let frames = || std::iter::once(catalog).chain(transcripts.iter().copied());
    let size = frames().try_fold(MAGIC.len(), |size, frame| {
        if frame.is_empty() || frame.len() > MAX_BUNDLE_BYTES {
            return Err("invalid bundle frame size");
        }
        let size = size + FRAME_HEADER + frame.len();
        if size > MAX_BUNDLE_BYTES {
            return Err("bundle exceeds size limit");
        }
        Ok(size)
    })?;
    let mut bytes = Vec::with_capacity(size);
    bytes.extend_from_slice(MAGIC);
    for frame in frames() {
        let len = u32::try_from(frame.len()).map_err(|_| "invalid bundle frame size")?;
        bytes.extend_from_slice(&len.to_be_bytes());
        bytes.extend_from_slice(frame);
    }
    Ok(bytes)
}

fn read_frame<'a>(remaining: &mut &'a [u8]) -> Result<&'a [u8], &'static str> {
    let (header, rest) = remaining
        .split_first_chunk::<FRAME_HEADER>()
        .ok_or("missing bundle frame header")?;
    let len = u32::from_be_bytes(*header) as usize;
    if len == 0 {
        return Err("empty bundle frame");
    }
    let (frame, tail) = rest.split_at_checked(len).ok_or("truncated bundle frame")?;
    *remaining = tail;
    Ok(frame)
}

/// Reads exactly the number of transcripts independently approved by the caller.
pub fn decode(input: &[u8], transcript_count: usize) -> Result<DecodedBundle<'_>, &'static str> {
    if !(1..=MAX_BUNDLE_TRANSCRIPTS).contains(&transcript_count) {
        return Err("invalid bundle transcript count");
    }
    if input.len() > MAX_BUNDLE_BYTES {
        return Err("bundle exceeds size limit");
    }
    let mut remaining = input.strip_prefix(MAGIC).ok_or("invalid bundle header")?;
    let catalog = read_frame(&mut remaining)?;
    let mut transcripts = Vec::with_capacity(transcript_count);
    for _ in 0..transcript_count {
        transcripts.push(read_frame(&mut remaining)?);
    }
    if !remaining.is_empty() {
        return Err("trailing bundle data");
    }
    Ok((catalog, transcripts))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retains_exact_frame_bytes_and_order() {
        let catalog = b"{ \"a\":1, \"a\":2 }";
        let transcripts: [&[u8]; 2] = [b"[]", b"{}"];
        let wire = encode(catalog, &transcripts).unwrap();
        assert_eq!(&wire[..9], b"T3CB\x01\0\0\0\x10");
        assert_eq!(
            decode(&wire, 2).unwrap(),
            (catalog.as_slice(), transcripts.to_vec())
        );
    }

    #[test]
    fn refuses_bad_header_count_truncation_empty_frames_or_trailing_bytes() {
        let wire = encode(b"{}", &[b"[]", b"[]"]).unwrap();
        for cut in 0..wire.len() {
            assert!(decode(&wire[..cut], 2).is_err());
        }
        for count in [0, 1, 3, 5, usize::MAX] {
            assert!(decode(&wire, count).is_err());
        }
        let mut malformed = wire.clone();
        malformed[4] = 2;
        assert!(decode(&malformed, 2).is_err());
        malformed[4] = 1;
        malformed[5..9].fill(0);
        assert!(decode(&malformed, 2).is_err());
        malformed[5..9].fill(255);
        assert!(decode(&malformed, 2).is_err());
        let mut extra = wire;
        extra.push(0);
        assert!(decode(&extra, 2).is_err());
        assert!(encode(b"", &[b"[]"]).is_err());
        assert!(encode(b"{}", &[b""]).is_err());
        assert!(encode(b"{}", &[]).is_err());
    }

    #[test]
    fn enforces_aggregate_limit_in_both_directions() {
        let edge = vec![1; MAX_BUNDLE_BYTES - MAGIC.len() - 2 * FRAME_HEADER - 1];
        let mut wire = encode(b"x", &[&edge]).unwrap();
        assert_eq!(wire.len(), MAX_BUNDLE_BYTES);
        assert_eq!(decode(&wire, 1).unwrap().1[0].len(), edge.len());
        assert!(encode(b"xx", &[&edge]).is_err());
        wire.push(1);
        assert!(decode(&wire, 1).is_err());
    }
}
