# 2026-12-14 Real-Hardware Validation - 5069-L310ER firmware 36: fragmented read reassembly

## Target

| Field | Value |
|---|---|
| Processor | CompactLogix 5380, 5069-L310ER/A |
| Firmware | 36 |
| Topology | Direct Ethernet to the controller's embedded port, route `[1,0]` (CPU slot 0) |
| Library | `main` at 2a0b28f (before) and the same tree with the reassembly fix (after) |
| Binding | Rust only (the fix is in the Rust core every binding calls) |
| Access | Read-only. No tag was written. |

## Safety and Restore Plan

Read-only session: Read Tag (`0x4C`), Read Tag Fragmented (`0x52`), and UDT
template/attribute reads. Requests were issued in short bursts of at most a few
dozen reads. Nothing to restore.

## Wire Captures

| Request | Reply (CIP bytes) | Meaning |
|---|---|---|
| `0x4C` whole 4,092-byte UDT | `CC 00 06 00 A0 02 1C EE` (8 bytes) | `0x06` with the type prefix and **no data** |
| `0x52` offset 0, same tag | 500 bytes: `D2 00 06 00 A0 02 1C EE` + 492 data | prefix + 492 data bytes |
| `0x52` offset 492, same tag | 500 bytes, again starting `D2 00 06 00 A0 02 1C EE` | **every fragment repeats the prefix** |
| `0x52` offset 488 on a 488-byte UDT | `D2 00 00 00 A0 02 97 9E` | offset counts data bytes; at the end, bare prefix, success |
| `0x52` offset 492 on the same 488-byte UDT | `D2 00 FF 01 05 21` | past the end: extended status `0x2105` |
| `0x4C` REAL array, count 128 | 498 bytes, status `0x06`, 492 data bytes | atomic arrays do carry data on `0x06` |

## Functional Results

`examples/fragmented_read_check.rs` compares `read_tag` with a raw `0x52` loop
that strips the prefix from every fragment, then cross-checks DINT array-member
elements read by member path (independent of the reassembly rule) against the
bytes at their offsets in the whole-tag read.

| Tag | Fragments | Data bytes | Before (2a0b28f) | After |
|---|---:|---:|---|---|
| Production UDT A | 3 | 1,308 | elements at bytes 492 and 988 read back as `A0 02 AF C1` (2 of 21 differ) | byte-identical; 21/21 elements equal (17 non-zero) |
| Production UDT B | 9 | 4,092 | type prefix at byte 492 | byte-identical |
| Production UDT C | 1 | 488 | identical (single fragment) | identical |

Before the fix, the offset advanced by prefix plus data, so each later fragment
started 4 data bytes late and the retained prefix filled exactly that gap: the
total length stayed correct while the 4 data bytes at every fragment boundary
were replaced by the type prefix.

## Anomalies and Interpretation

- The CODEX-AZ brief assumed only the first fragment carries the type prefix;
  its hardware evidence cites a capture of the offset-0 fragment only. The
  5069-L330ERM firmware-38 release record reports two-fragment whole-UDT reads
  as passing. This record does not establish why that run did not show the
  corruption: the corrupted bytes keep the total length, and only the 4 bytes
  at each fragment boundary change, so a check that does not compare those
  bytes cannot see it. Re-running `examples/fragmented_read_check.rs` on that
  controller would settle whether its firmware repeats the prefix.
- The test simulator modelled the same assumption, so simulator tests passed.
  It now models the captured format, including the data-less `0x06` reply to a
  plain read of a large structure.

## Restore Confirmation

Not applicable: read-only.

## Verdict

PASS after the fix. Before the fix, reads spanning more than one fragment
returned corrupted bytes at every fragment boundary.
