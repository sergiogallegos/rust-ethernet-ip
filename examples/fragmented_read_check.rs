//! Read-only hardware check for Read Tag Fragmented (`0x52`) reassembly.
//!
//! Reads one structure tag twice: through `EipClient::read_tag`, and through a
//! raw `0x52` loop that strips the abbreviated type prefix from every fragment
//! and advances the offset by data bytes. Both results must be byte-identical.
//! Optionally cross-checks DINT array-member elements, read by member path,
//! against the bytes at their offsets in the whole-tag read; this does not rely
//! on the reassembly rule under test.
//!
//! Any difference is printed, then the tool exits with an error.
//!
//! The tool never writes. Use a tag larger than one reply (about 492 data bytes)
//! so the read spans several fragments.
//!
//! ```text
//! TEST_PLC_ADDRESS=10.0.0.10:44818 TEST_PLC_SLOT=0 \
//!   cargo run --example fragmented_read_check -- MyLargeUdt
//! # plus element cross-check: member name, member byte offset, first..last index
//!   cargo run --example fragmented_read_check -- MyLargeUdt Values 104 90 99
//! ```

use rust_ethernet_ip::{EipClient, PlcValue, RoutePath};
use std::env;

const READ_TAG_FRAGMENTED: u8 = 0x52;
const STATUS_SUCCESS: u8 = 0x00;
const STATUS_PARTIAL_TRANSFER: u8 = 0x06;
const MAX_FRAGMENTS: usize = 256;
/// Structure type `0x02A0`, little-endian; a 2-byte structure handle follows it.
const STRUCTURE_TYPE: [u8; 2] = [0xA0, 0x02];

type BoxError = Box<dyn std::error::Error>;

fn symbolic_path(tag: &str) -> Vec<u8> {
    let mut path = Vec::new();
    for segment in tag.split('.') {
        path.push(0x91);
        path.push(segment.len() as u8);
        path.extend_from_slice(segment.as_bytes());
        if segment.len() % 2 == 1 {
            path.push(0);
        }
    }
    path
}

fn read_fragmented_request(tag: &str, offset: u32) -> Vec<u8> {
    let path = symbolic_path(tag);
    let mut request = vec![READ_TAG_FRAGMENTED, (path.len() / 2) as u8];
    request.extend_from_slice(&path);
    request.extend_from_slice(&1u16.to_le_bytes());
    request.extend_from_slice(&offset.to_le_bytes());
    request
}

/// Returns the CIP reply carried in the unconnected data item (`0x00B2`).
fn unconnected_item(response: &[u8]) -> Result<&[u8], BoxError> {
    for start in 0..response.len().saturating_sub(4) {
        if response[start] == 0xB2 && response[start + 1] == 0x00 {
            let len = u16::from_le_bytes([response[start + 2], response[start + 3]]) as usize;
            if start + 4 + len == response.len() {
                return Ok(&response[start + 4..]);
            }
        }
    }
    Err("no unconnected data item in reply".into())
}

/// Returns the data bytes of a `0x52` reply payload, without its type prefix.
fn strip_type_prefix(payload: &[u8]) -> Result<&[u8], BoxError> {
    let prefix_len = if payload.starts_with(&STRUCTURE_TYPE) {
        4
    } else {
        2
    };
    payload.get(prefix_len..).ok_or_else(|| {
        format!("0x52 reply ends inside its {prefix_len}-byte type prefix: {payload:02X?}").into()
    })
}

/// Fails unless both whole-tag reads match and no member element differs.
fn verdict(library: &[u8], spec: &[u8], different_elements: usize) -> Result<(), BoxError> {
    if library != spec {
        return Err(format!(
            "read_tag returned {} bytes that do not match the {} bytes of the raw 0x52 read",
            library.len(),
            spec.len()
        )
        .into());
    }
    if different_elements > 0 {
        return Err(format!(
            "{different_elements} member element(s) differ from the whole-tag read"
        )
        .into());
    }
    Ok(())
}

/// Spec reassembly: (fragment count, data bytes without any type prefix).
async fn raw_fragmented_read(client: &EipClient, tag: &str) -> Result<(usize, Vec<u8>), BoxError> {
    let mut data = Vec::new();
    for fragment in 1..=MAX_FRAGMENTS {
        let response = client
            .send_cip_request(&read_fragmented_request(tag, data.len() as u32))
            .await?;
        let reply = unconnected_item(&response)?;
        if reply.len() < 6 {
            return Err(format!("short 0x52 reply: {reply:02X?}").into());
        }
        let status = reply[2];
        if status != STATUS_SUCCESS && status != STATUS_PARTIAL_TRANSFER {
            return Err(format!("0x52 status 0x{status:02X}: {reply:02X?}").into());
        }
        data.extend_from_slice(strip_type_prefix(&reply[4..])?);
        if status == STATUS_SUCCESS {
            return Ok((fragment, data));
        }
    }
    Err("too many fragments".into())
}

#[tokio::main]
async fn main() -> Result<(), BoxError> {
    let args: Vec<String> = env::args().skip(1).collect();
    let Some(tag) = args.first() else {
        return Err("usage: fragmented_read_check <tag> [member offset first last]".into());
    };
    let address = env::var("TEST_PLC_ADDRESS").unwrap_or_else(|_| "192.168.0.1:44818".into());
    let slot: u8 = env::var("TEST_PLC_SLOT")
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let mut client = EipClient::with_route_path(&address, RoutePath::new().add_slot(slot)).await?;

    let (fragments, spec) = raw_fragmented_read(&client, tag).await?;
    let PlcValue::Udt(udt) = client.read_tag(tag).await? else {
        return Err(format!("'{tag}' is not a structure").into());
    };
    // UdtData keeps the 2-byte structure handle ahead of the member bytes.
    let library = udt.data.get(2..).unwrap_or_default();
    let first_difference = library
        .iter()
        .zip(spec.iter())
        .position(|(lhs, rhs)| lhs != rhs);
    println!(
        "{tag}: {fragments} fragment(s), {} data bytes; read_tag {} bytes; identical={}; first difference={first_difference:?}",
        spec.len(),
        library.len(),
        library == spec.as_slice()
    );

    let mut different = 0;
    if let [_, member, offset, first, last] = args.as_slice() {
        let offset: usize = offset.parse()?;
        let (first, last): (usize, usize) = (first.parse()?, last.parse()?);
        let (mut equal, mut non_zero) = (0, 0);
        for index in first..=last {
            let at = offset + 4 * index;
            let Some(whole) = library.get(at..at + 4) else {
                return Err(format!("{member}[{index}] lies past the tag data").into());
            };
            let PlcValue::Dint(value) =
                client.read_tag(&format!("{tag}.{member}[{index}]")).await?
            else {
                return Err(format!("{member}[{index}] is not a DINT").into());
            };
            let element = value.to_le_bytes();
            non_zero += usize::from(value != 0);
            if element == whole {
                equal += 1;
            } else {
                different += 1;
                println!(
                    "  {member}[{index}] at byte {at}: whole-tag {whole:02X?}, member {element:02X?}"
                );
            }
        }
        println!(
            "{member}[{first}..={last}]: {equal} equal, {different} different, {non_zero} non-zero"
        );
    }
    verdict(library, &spec, different)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_type_prefix_returns_the_data_after_the_prefix() {
        let structure = [0xA0, 0x02, 0x1C, 0xEE, 1, 2, 3];
        assert_eq!(strip_type_prefix(&structure).unwrap(), [1, 2, 3]);
        let dint = [0xC4, 0x00, 1, 2, 3, 4];
        assert_eq!(strip_type_prefix(&dint).unwrap(), [1, 2, 3, 4]);
    }

    #[test]
    fn strip_type_prefix_accepts_a_prefix_without_data() {
        assert!(
            strip_type_prefix(&[0xA0, 0x02, 0x1C, 0xEE])
                .unwrap()
                .is_empty()
        );
        assert!(strip_type_prefix(&[0xC4, 0x00]).unwrap().is_empty());
    }

    #[test]
    fn strip_type_prefix_rejects_a_cut_prefix() {
        // Payloads of the six- and seven-byte structure replies, then shorter ones.
        for payload in [&[0xA0, 0x02][..], &[0xA0, 0x02, 0x1C], &[0xC4], &[]] {
            let error = strip_type_prefix(payload).unwrap_err().to_string();
            assert!(error.contains("type prefix"), "{payload:02X?}: {error}");
        }
    }

    #[test]
    fn verdict_passes_only_when_everything_matches() {
        assert!(verdict(&[1, 2, 3], &[1, 2, 3], 0).is_ok());
    }

    #[test]
    fn verdict_fails_when_a_whole_tag_byte_differs() {
        assert!(verdict(&[1, 9, 3], &[1, 2, 3], 0).is_err());
    }

    #[test]
    fn verdict_fails_when_the_lengths_differ() {
        assert!(verdict(&[1, 2], &[1, 2, 3], 0).is_err());
        assert!(verdict(&[1, 2, 3], &[1, 2], 0).is_err());
    }

    #[test]
    fn verdict_fails_when_a_member_element_differs() {
        assert!(verdict(&[1, 2, 3], &[1, 2, 3], 1).is_err());
    }
}
