# 2026-12-14 Real-Hardware Validation — 5069-L310ER firmware 36: batches with a failing operation

## Target

| Field | Value |
|---|---|
| Processor | CompactLogix 5380, 5069-L310ER/A |
| Firmware | 36 |
| Topology | Direct Ethernet to the controller's embedded port, route `[1,0]` (CPU slot 0) |
| Binding | Rust, scratch program against the library |
| Access | Read-only |

## Safety and Restore Plan

Read-only: two reads, one of an existing DINT and one of a tag name that does
not exist. Nothing to restore.

## Wire Capture

A Multiple Service Packet with both Read Tag services, sent raw, returned:

```text
8A 00 1E 00 02 00 06 00 10 00 CC 00 00 00 C4 00 00 00 00 00 CC 00 04 01 00 00
```

General status `0x1E` (embedded service error), two offsets, then both embedded
replies: the first read succeeded (`CC 00 00 00`, DINT 0), the second failed
with `0x04` (path segment error).

## Results

| Build | `execute_batch` result for the DINT | Result for the unknown tag |
|---|---|---|
| Before | `Err(Multiple Service Response error: 0x1E)` | same error |
| After | `Ok(Some(Dint(0)))` | `Err(CipError { status: 4 })` |

## Restore Confirmation

Not applicable: read-only.

## Verdict

PASS.
