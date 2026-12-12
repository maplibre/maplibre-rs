//! Wire form of a tile's provided-images report: a fixed header, then the flat names, then
//! whether the request covered only some sources and each reported source's names.

#[cfg(any(test, feature = "renderer"))]
use maplibre::coords::{WorldTileCoords, ZoomLevel};
use maplibre::sdf::provided::{ProvidedImagesReport, ProvidedImagesState};

fn push_names(out: &mut Vec<u8>, names: &[String]) {
    out.extend_from_slice(&(names.len() as u32).to_le_bytes());
    for name in names {
        out.extend_from_slice(&(name.len() as u32).to_le_bytes());
        out.extend_from_slice(name.as_bytes());
    }
}

pub(super) fn encode_provided_report(report: &ProvidedImagesReport) -> Vec<u8> {
    let names_len = |names: &[String]| 4 + names.iter().map(|s| 4 + s.len()).sum::<usize>();
    let extra = names_len(&report.names)
        + 5
        + report
            .sources
            .iter()
            .map(|(source, names)| 4 + source.len() + names_len(names))
            .sum::<usize>();
    let mut out = Vec::with_capacity(23 + extra);
    out.extend_from_slice(&report.coords.x.to_le_bytes());
    out.extend_from_slice(&report.coords.y.to_le_bytes());
    out.push(u8::from(report.coords.z));
    out.push(match report.state {
        ProvidedImagesState::Awaiting => 0,
        ProvidedImagesState::Settled => 1,
        ProvidedImagesState::Retry => 2,
    });
    out.push(u8::from(report.attempt.is_some()));
    out.extend_from_slice(&report.attempt.unwrap_or(0).to_le_bytes());
    out.extend_from_slice(&report.pixel_ratio.to_le_bytes());
    push_names(&mut out, &report.names);
    out.push(u8::from(report.partial));
    out.extend_from_slice(&(report.sources.len() as u32).to_le_bytes());
    for (source, names) in &report.sources {
        out.extend_from_slice(&(source.len() as u32).to_le_bytes());
        out.extend_from_slice(source.as_bytes());
        push_names(&mut out, names);
    }
    out
}

#[cfg(any(test, feature = "renderer"))]
fn read_u32(rest: &mut &[u8]) -> Option<usize> {
    let (bytes, after) = rest.split_first_chunk::<4>()?;
    *rest = after;
    Some(u32::from_le_bytes(*bytes) as usize)
}

#[cfg(any(test, feature = "renderer"))]
fn read_string(rest: &mut &[u8]) -> Option<String> {
    let len = read_u32(rest)?;
    let (bytes, after) = rest.split_at_checked(len)?;
    *rest = after;
    std::str::from_utf8(bytes).ok().map(str::to_owned)
}

#[cfg(any(test, feature = "renderer"))]
fn read_names(rest: &mut &[u8]) -> Option<Vec<String>> {
    let count = read_u32(rest)?;
    let mut names = Vec::with_capacity(count.min(256));
    for _ in 0..count {
        names.push(read_string(rest)?);
    }
    Some(names)
}

#[cfg(any(test, feature = "renderer"))]
pub(super) fn decode_provided_report(slice: &[u8]) -> Option<ProvidedImagesReport> {
    let (hdr, mut rest) = slice.split_first_chunk::<23>()?;
    let coords = WorldTileCoords {
        x: i32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]),
        y: i32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]),
        z: ZoomLevel::new(hdr[8]),
    };
    let state = match hdr[9] {
        0 => ProvidedImagesState::Awaiting,
        1 => ProvidedImagesState::Settled,
        2 => ProvidedImagesState::Retry,
        _ => return None,
    };
    let attempt = match hdr[10] {
        0 => None,
        1 => Some(u64::from_le_bytes([
            hdr[11], hdr[12], hdr[13], hdr[14], hdr[15], hdr[16], hdr[17], hdr[18],
        ])),
        _ => return None,
    };
    let pixel_ratio = f32::from_le_bytes([hdr[19], hdr[20], hdr[21], hdr[22]]);
    let names = read_names(&mut rest)?;
    let (partial, after) = rest.split_first()?;
    rest = after;
    let partial = match partial {
        0 => false,
        1 => true,
        _ => return None,
    };
    let count = read_u32(&mut rest)?;
    let mut sources = Vec::with_capacity(count.min(64));
    for _ in 0..count {
        let source = read_string(&mut rest)?;
        sources.push((source, read_names(&mut rest)?));
    }
    rest.is_empty().then_some(ProvidedImagesReport {
        coords,
        attempt,
        names,
        sources,
        partial,
        pixel_ratio,
        state,
    })
}
