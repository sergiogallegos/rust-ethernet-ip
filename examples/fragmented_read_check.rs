//! Read-only hardware check for Read Tag Fragmented (`0x52`) reassembly.
//!
//! Reads one structure tag twice: through `EipClient::read_tag`, and through a
//! raw `0x52` loop that strips the abbreviated type prefix from every fragment
//! and advances the offset by data bytes. Both results must be byte-identical.
//! Optionally cross-checks DINT array-member elements, read by member path,
//! against the bytes at their offsets in the whole-tag read; this does not rely
//! on the reassembly rule under test.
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
        let data_type = u16::from_le_bytes([reply[4], reply[5]]);
        let prefix_len = if data_type == 0x02A0 { 4 } else { 2 };
        data.extend_from_slice(&reply[4 + prefix_len..]);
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

    if let [_, member, offset, first, last] = args.as_slice() {
        let offset: usize = offset.parse()?;
        let (first, last): (usize, usize) = (first.parse()?, last.parse()?);
        let (mut equal, mut different, mut non_zero) = (0, 0, 0);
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
    Ok(())
}
