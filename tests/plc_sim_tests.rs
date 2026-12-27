mod plc_sim;

use plc_sim::{LaterFragmentFault, SimBehavior, SimulatedPlc};
use rust_ethernet_ip::error::EtherNetIpError;
use rust_ethernet_ip::{BatchConfig, BatchError, BatchOperation, EipClient, PlcValue};

#[tokio::test]
async fn simulated_plc_read_write_dint() {
    let sim = SimulatedPlc::start().await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");

    let initial = client.read_tag("DINT_TAG").await.expect("read");
    assert_eq!(initial, PlcValue::Dint(1234));

    client
        .write_tag("DINT_TAG", PlcValue::Dint(4321))
        .await
        .expect("write");

    let updated = client.read_tag("DINT_TAG").await.expect("read");
    assert_eq!(updated, PlcValue::Dint(4321));
}

#[tokio::test]
async fn simulated_plc_read_write_dint_bit_syntax() {
    let sim = SimulatedPlc::start().await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");

    client
        .write_tag("DINT_TAG", PlcValue::Dint(0))
        .await
        .expect("clear DINT");

    assert_eq!(
        client.read_tag("DINT_TAG.0").await.expect("read bit 0"),
        PlcValue::Bool(false)
    );
    assert_eq!(
        client.read_tag("DINT_TAG.15").await.expect("read bit 15"),
        PlcValue::Bool(false)
    );
    assert_eq!(
        client.read_tag("DINT_TAG.31").await.expect("read bit 31"),
        PlcValue::Bool(false)
    );

    client
        .write_tag("DINT_TAG.0", PlcValue::Bool(true))
        .await
        .expect("write bit 0");
    client
        .write_tag("DINT_TAG.15", PlcValue::Bool(true))
        .await
        .expect("write bit 15");
    client
        .write_tag("DINT_TAG.31", PlcValue::Bool(true))
        .await
        .expect("write bit 31");

    assert_eq!(
        client.read_tag("DINT_TAG.0").await.expect("read bit 0"),
        PlcValue::Bool(true)
    );
    assert_eq!(
        client.read_tag("DINT_TAG.15").await.expect("read bit 15"),
        PlcValue::Bool(true)
    );
    assert_eq!(
        client.read_tag("DINT_TAG.31").await.expect("read bit 31"),
        PlcValue::Bool(true)
    );
    assert_eq!(
        client.read_tag("DINT_TAG").await.expect("read DINT"),
        PlcValue::Dint(0x8000_8001u32 as i32)
    );

    client
        .write_tag("DINT_TAG.15", PlcValue::Bool(false))
        .await
        .expect("clear bit 15");

    assert_eq!(
        client.read_tag("DINT_TAG").await.expect("read DINT"),
        PlcValue::Dint(0x8000_0001u32 as i32)
    );
}

#[tokio::test]
async fn simulated_plc_read_write_bool_real_string() {
    let sim = SimulatedPlc::start().await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");

    let bool_val = client.read_tag("BOOL_TAG").await.expect("read");
    assert_eq!(bool_val, PlcValue::Bool(true));

    let real_val = client.read_tag("REAL_TAG").await.expect("read");
    assert_eq!(real_val, PlcValue::Real(3.0));

    let string_val = client.read_tag("STRING_TAG").await.expect("read");
    assert_eq!(string_val, PlcValue::String("Hello PLC".to_string()));

    client
        .write_tag("BOOL_TAG", PlcValue::Bool(false))
        .await
        .expect("write");
    client
        .write_tag("REAL_TAG", PlcValue::Real(std::f32::consts::TAU))
        .await
        .expect("write");
    client
        .write_tag("STRING_TAG", PlcValue::String("Updated".to_string()))
        .await
        .expect("write");

    let bool_updated = client.read_tag("BOOL_TAG").await.expect("read");
    assert_eq!(bool_updated, PlcValue::Bool(false));

    let real_updated = client.read_tag("REAL_TAG").await.expect("read");
    assert_eq!(real_updated, PlcValue::Real(std::f32::consts::TAU));

    let string_updated = client.read_tag("STRING_TAG").await.expect("read");
    assert_eq!(string_updated, PlcValue::String("Updated".to_string()));
}

#[tokio::test]
async fn simulated_plc_string_write_shorter_value_clears_residue() {
    let sim = SimulatedPlc::start().await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");

    client
        .write_tag("STRING_TAG", PlcValue::String("LongerValue".to_string()))
        .await
        .expect("write longer string");
    client
        .write_tag("STRING_TAG", PlcValue::String("Hi".to_string()))
        .await
        .expect("write shorter string");

    let updated = client.read_tag("STRING_TAG").await.expect("read");
    assert_eq!(updated, PlcValue::String("Hi".to_string()));
}

#[tokio::test]
async fn simulated_plc_large_custom_string_round_trips_with_fragmentation() {
    let sim = SimulatedPlc::start().await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");

    let initial = client
        .read_string_tag("LARGE_STRING")
        .await
        .expect("fragmented read large string");
    assert_eq!(initial, "Large initial value");

    let updated = "X".repeat(520);
    client
        .write_tag("LARGE_STRING", PlcValue::String(updated.clone()))
        .await
        .expect("fragmented write large string");

    let read_back = client
        .read_string_tag("LARGE_STRING")
        .await
        .expect("read back fragmented string");
    assert_eq!(read_back, updated);
}

#[tokio::test]
async fn simulated_plc_large_udt_read_reassembles_fragments_byte_exact() {
    // Logix repeats the abbreviated type prefix in every Read Tag Fragmented reply
    // and counts the request offset in data bytes (captured on a CompactLogix 5380).
    // A 1308-byte structure spans three fragments; position-encoded bytes expose any
    // duplicated prefix or skipped data at the 492-byte fragment boundaries.
    let sim = SimulatedPlc::start().await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");

    let before = sim.send_rr_count();
    let value = client.read_tag("LARGE_UDT").await.expect("read large UDT");
    let round_trips = sim.send_rr_count() - before;

    let PlcValue::Udt(udt) = value else {
        panic!("expected a UDT value, got {value:?}");
    };
    let mut expected = 0xC1AFu16.to_le_bytes().to_vec();
    expected.extend((0..1308usize).map(|index| (index % 251) as u8));
    assert_eq!(udt.data.len(), expected.len(), "reassembled length");
    let first_mismatch = udt
        .data
        .iter()
        .zip(expected.iter())
        .position(|(actual, wanted)| actual != wanted);
    assert_eq!(first_mismatch, None, "reassembled bytes differ");
    // One plain Read Tag answered 0x06 without data, then three fragments.
    assert_eq!(round_trips, 4, "CIP round trips for one large UDT read");
}

#[tokio::test]
async fn malformed_later_fragment_fails_the_read_instead_of_returning_shifted_data() {
    // The reassembled length cannot reveal a misplaced fragment, so anything
    // but the expected type prefix must fail the read, and an empty partial
    // fragment must not loop forever.
    for (fault, expected) in [
        (LaterFragmentFault::ChangedPrefix, "changed type prefix"),
        (LaterFragmentFault::MissingPrefix, "changed type prefix"),
        (LaterFragmentFault::EmptyPartial, "empty partial fragment"),
    ] {
        let sim = SimulatedPlc::start_with_behavior(SimBehavior {
            later_fragment_fault: Some(fault),
            ..SimBehavior::default()
        })
        .await;
        let mut client = EipClient::connect(&format!("{}", sim.address))
            .await
            .expect("connect");

        let before = sim.send_rr_count();
        let error = client
            .read_tag("LARGE_UDT")
            .await
            .expect_err("a malformed fragment must fail the read");
        assert!(
            matches!(&error, EtherNetIpError::Protocol(message)
                if message.contains(expected) && message.contains("offset 492")),
            "{fault:?}: {error}"
        );
        assert_eq!(
            sim.send_rr_count() - before,
            3,
            "plain read, first fragment, malformed fragment: {fault:?}"
        );
        // The session is still usable.
        client.read_tag("DINT_TAG").await.expect("next read");
    }
}

#[tokio::test]
async fn simulated_plc_batch_string_write_read_round_trip() {
    let sim = SimulatedPlc::start().await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");

    let writes = vec![
        ("STRING_TAG", PlcValue::String("Batch Updated".to_string())),
        ("DINT_TAG", PlcValue::Dint(2468)),
    ];
    let write_results = client.write_tags_batch(&writes).await.expect("batch write");
    assert_eq!(write_results.len(), 2);
    for (tag, result) in write_results {
        result.unwrap_or_else(|err| panic!("{tag} batch write failed: {err:?}"));
    }

    let reads = client
        .read_tags_batch(&["STRING_TAG", "DINT_TAG"])
        .await
        .expect("batch read");
    assert_eq!(reads.len(), 2);
    assert_eq!(
        reads[0].1.as_ref().expect("STRING read"),
        &PlcValue::String("Batch Updated".to_string())
    );
    assert_eq!(
        reads[1].1.as_ref().expect("DINT read"),
        &PlcValue::Dint(2468)
    );
}

#[tokio::test]
#[expect(deprecated, reason = "CODEX-AP pins retired compatibility APIs")]
async fn retired_string_apis_return_unsupported_without_network_write() {
    let sim = SimulatedPlc::start().await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");

    for result in [
        client.write_string("STRING_TAG", "value").await,
        client
            .write_ab_string_components("STRING_TAG", "value")
            .await,
        client.write_ab_string_udt("STRING_TAG", "value").await,
        client.write_string_connected("STRING_TAG", "value").await,
        client.write_string_unconnected("STRING_TAG", "value").await,
    ] {
        assert!(matches!(
            result,
            Err(EtherNetIpError::Unsupported { reason, .. })
                if reason.contains("write_tag")
        ));
    }

    client
        .write_tag("STRING_TAG", PlcValue::String("value".to_string()))
        .await
        .expect("maintained STRING path should still work");
}

#[tokio::test]
#[expect(deprecated, reason = "CODEX-AP pins retired offset APIs")]
async fn retired_udt_offset_apis_return_unsupported() {
    let sim = SimulatedPlc::start().await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");

    let read = client
        .read_udt_member_by_offset("UDT_TAG", 0, 4, 0x00C4)
        .await;
    assert!(matches!(
        read,
        Err(EtherNetIpError::Unsupported { api, reason })
            if api == "read_udt_member_by_offset" && reason.contains("CIP reply envelope")
    ));

    let write = client
        .write_udt_member_by_offset("UDT_TAG", 0, 4, 0x00C4, PlcValue::Dint(1))
        .await;
    assert!(matches!(
        write,
        Err(EtherNetIpError::Unsupported { api, reason })
            if api == "write_udt_member_by_offset" && reason.contains("envelope bytes")
    ));
}

#[tokio::test]
async fn simulated_plc_read_write_dint_array_element() {
    let sim = SimulatedPlc::start().await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");

    let initial = client.read_tag("DINT_ARRAY[1]").await.expect("read");
    assert_eq!(initial, PlcValue::Dint(20));

    client
        .write_tag("DINT_ARRAY[1]", PlcValue::Dint(55))
        .await
        .expect("write");

    let updated = client.read_tag("DINT_ARRAY[1]").await.expect("read");
    assert_eq!(updated, PlcValue::Dint(55));
}

#[tokio::test]
async fn simulated_plc_write_array_element_member_preserves_member_suffix() {
    let sim = SimulatedPlc::start().await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");

    assert_eq!(
        client
            .read_tag("UDT_ARRAY[3].DINT_MEMBER")
            .await
            .expect("initial read"),
        PlcValue::Dint(30)
    );

    client
        .write_tag("UDT_ARRAY[3].DINT_MEMBER", PlcValue::Dint(77))
        .await
        .expect("write member");

    assert_eq!(
        client
            .read_tag("UDT_ARRAY[3].DINT_MEMBER")
            .await
            .expect("updated read"),
        PlcValue::Dint(77)
    );
}

#[tokio::test]
async fn simulated_plc_bool_array_cross_dword_read_write() {
    let sim = SimulatedPlc::start().await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");

    for (index, expected) in [(0, true), (31, false), (32, false), (33, true), (63, true)] {
        let value = client
            .read_tag(&format!("BOOL_ARRAY[{index}]"))
            .await
            .expect("read bool array element");
        assert_eq!(value, PlcValue::Bool(expected), "index {index}");
    }

    client
        .write_tag("BOOL_ARRAY[5]", PlcValue::Bool(true))
        .await
        .expect("write BOOL_ARRAY[5]");
    client
        .write_tag("BOOL_ARRAY[35]", PlcValue::Bool(false))
        .await
        .expect("write BOOL_ARRAY[35]");
    client
        .write_tag("BOOL_ARRAY[63]", PlcValue::Bool(false))
        .await
        .expect("write BOOL_ARRAY[63]");

    assert_eq!(
        client.read_tag("BOOL_ARRAY[5]").await.expect("read [5]"),
        PlcValue::Bool(true)
    );
    assert_eq!(
        client.read_tag("BOOL_ARRAY[35]").await.expect("read [35]"),
        PlcValue::Bool(false)
    );
    assert_eq!(
        client.read_tag("BOOL_ARRAY[63]").await.expect("read [63]"),
        PlcValue::Bool(false)
    );
}

#[tokio::test]
async fn simulated_plc_batch_bool_array_cross_dword_read_write() {
    let sim = SimulatedPlc::start().await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");

    let writes = vec![
        ("BOOL_ARRAY[5]", PlcValue::Bool(true)),
        ("BOOL_ARRAY[35]", PlcValue::Bool(false)),
        ("BOOL_ARRAY[63]", PlcValue::Bool(false)),
    ];
    let write_results = client.write_tags_batch(&writes).await.expect("batch write");
    assert_eq!(write_results.len(), 3);
    for (tag, result) in write_results {
        result.unwrap_or_else(|err| panic!("{tag} batch write failed: {err:?}"));
    }

    // BOOL_ARRAY[35] shares bit position 3 with BOOL_ARRAY[3], but lives in
    // DWORD[1]. Writing [35] must not alias back onto DWORD[0].
    assert_eq!(
        client.read_tag("BOOL_ARRAY[3]").await.expect("read [3]"),
        PlcValue::Bool(true)
    );

    let reads = client
        .read_tags_batch(&["BOOL_ARRAY[5]", "BOOL_ARRAY[35]", "BOOL_ARRAY[63]"])
        .await
        .expect("batch read");

    assert_eq!(reads.len(), 3);
    assert_eq!(
        reads[0].1.as_ref().expect("BOOL_ARRAY[5] read"),
        &PlcValue::Bool(true)
    );
    assert_eq!(
        reads[1].1.as_ref().expect("BOOL_ARRAY[35] read"),
        &PlcValue::Bool(false)
    );
    assert_eq!(
        reads[2].1.as_ref().expect("BOOL_ARRAY[63] read"),
        &PlcValue::Bool(false)
    );
}

#[tokio::test]
async fn bool_array_dword_index_uses_element_segment() {
    let sim = SimulatedPlc::start().await;
    let addr = format!("{}", sim.address);
    let client = EipClient::connect(&addr).await.expect("connect");

    let request = client.build_read_array_request("BOOL_ARRAY", 1, 1);
    assert!(
        request.windows(2).any(|window| window == [0x28, 0x01]),
        "expected DWORD[1] 8-bit element segment in request: {request:02X?}"
    );
}

#[tokio::test]
async fn simulated_plc_nested_bool_array_element_read_write() {
    let sim = SimulatedPlc::start().await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");

    for (index, expected) in [
        (0, true),
        (1, false),
        (31, false),
        (32, false),
        (33, true),
        (63, true),
    ] {
        let value = client
            .read_tag(&format!("UDT_ARRAY[3].BOOL_NESTED[{index}]"))
            .await
            .expect("read nested bool array element");
        assert_eq!(value, PlcValue::Bool(expected), "index {index}");
    }

    assert!(matches!(
        client
            .read_tag("UDT_ARRAY[3].BOOL_NESTED[0]")
            .await
            .expect("read nested bit 0"),
        PlcValue::Bool(_)
    ));

    client
        .write_tag("UDT_ARRAY[3].BOOL_NESTED[5]", PlcValue::Bool(true))
        .await
        .expect("write nested [5]");
    client
        .write_tag("UDT_ARRAY[3].BOOL_NESTED[35]", PlcValue::Bool(false))
        .await
        .expect("write nested [35]");
    client
        .write_tag("UDT_ARRAY[3].BOOL_NESTED[63]", PlcValue::Bool(false))
        .await
        .expect("write nested [63]");

    assert_eq!(
        client
            .read_tag("UDT_ARRAY[3].BOOL_NESTED[5]")
            .await
            .expect("read nested [5]"),
        PlcValue::Bool(true)
    );
    assert_eq!(
        client
            .read_tag("UDT_ARRAY[3].BOOL_NESTED[35]")
            .await
            .expect("read nested [35]"),
        PlcValue::Bool(false)
    );
    assert_eq!(
        client
            .read_tag("UDT_ARRAY[3].BOOL_NESTED[63]")
            .await
            .expect("read nested [63]"),
        PlcValue::Bool(false)
    );
}

#[tokio::test]
async fn simulated_plc_read_array_range_dint() {
    let sim = SimulatedPlc::start().await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");
    let values = client
        .read_array_range("DINT_ARRAY", 0, 10)
        .await
        .expect("read range");

    assert_eq!(
        values,
        vec![
            PlcValue::Dint(10),
            PlcValue::Dint(20),
            PlcValue::Dint(30),
            PlcValue::Dint(40),
            PlcValue::Dint(50),
            PlcValue::Dint(60),
            PlcValue::Dint(70),
            PlcValue::Dint(80),
            PlcValue::Dint(90),
            PlcValue::Dint(100),
        ]
    );
}

#[tokio::test]
async fn simulated_plc_read_array_range_real() {
    let sim = SimulatedPlc::start().await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");
    let values = client
        .read_array_range("REAL_ARRAY", 0, 10)
        .await
        .expect("read range");

    assert_eq!(
        values,
        vec![
            PlcValue::Real(1.5),
            PlcValue::Real(2.5),
            PlcValue::Real(3.5),
            PlcValue::Real(4.5),
            PlcValue::Real(5.5),
            PlcValue::Real(6.5),
            PlcValue::Real(7.5),
            PlcValue::Real(8.5),
            PlcValue::Real(9.5),
            PlcValue::Real(10.5),
        ]
    );
}

#[tokio::test]
async fn batch_stops_after_a_0x1e_packet_when_continue_on_error_is_off() {
    // The simulator answers a packet with a failed service with 0x1E, like a
    // CompactLogix 5380. With continue_on_error off, the packet fails as a
    // whole, as before, and the write packet that follows is not sent.
    let sim = SimulatedPlc::start().await;
    let mut client = batch_client(&sim, false).await;

    let result = client.execute_batch(&read_then_write_dint()).await;

    let error = result.expect_err("the 0x1E packet stops the batch");
    assert!(
        error.to_string().contains("0x1E"),
        "previous packet-level error: {error}"
    );
    assert_eq!(sim.write_count("DINT_TAG"), 0, "the write was not sent");
}

#[tokio::test]
async fn batch_continues_after_a_0x00_packet_with_an_embedded_error() {
    // A controller that keeps general status 0x00 when an embedded service
    // failed: the failed operation gets its own error and, as before, the
    // next packet still runs even with continue_on_error off.
    let sim = SimulatedPlc::start_with_behavior(SimBehavior {
        msp_general_status: Some(0x00),
        ..SimBehavior::default()
    })
    .await;
    let mut client = batch_client(&sim, false).await;

    let results = client
        .execute_batch(&read_then_write_dint())
        .await
        .expect("a 0x00 packet does not stop the batch");

    assert_eq!(results.len(), 2);
    assert!(results[0].result.is_err(), "{:?}", results[0].result);
    assert!(results[1].result.is_ok(), "{:?}", results[1].result);
    assert_eq!(sim.write_count("DINT_TAG"), 1, "the next packet ran");
    assert_eq!(
        client.read_tag("DINT_TAG").await.expect("read back"),
        PlcValue::Dint(4242)
    );
}

async fn batch_client(sim: &SimulatedPlc, continue_on_error: bool) -> EipClient {
    let mut client = EipClient::connect(&format!("{}", sim.address))
        .await
        .expect("connect");
    client.configure_batch_operations(BatchConfig {
        max_operations_per_packet: 1,
        continue_on_error,
        optimize_packet_packing: false,
        ..BatchConfig::default()
    });
    client
}

fn read_then_write_dint() -> [BatchOperation; 2] {
    [
        BatchOperation::Read {
            tag_name: "NO_SUCH_TAG".to_string(),
        },
        BatchOperation::Write {
            tag_name: "DINT_TAG".to_string(),
            value: PlcValue::Dint(4242),
        },
    ]
}

#[tokio::test]
async fn batch_gives_per_operation_results_for_a_0x00_packet_with_continue_on_error() {
    let sim = SimulatedPlc::start_with_behavior(SimBehavior {
        msp_general_status: Some(0x00),
        ..SimBehavior::default()
    })
    .await;
    let mut client = batch_client(&sim, true).await;

    let results = client
        .execute_batch(&read_then_write_dint())
        .await
        .expect("batch");

    assert_eq!(results.len(), 2);
    assert!(results[0].result.is_err(), "{:?}", results[0].result);
    assert!(results[1].result.is_ok(), "{:?}", results[1].result);
    assert_eq!(sim.write_count("DINT_TAG"), 1);
}

#[tokio::test]
async fn batch_fails_the_packet_on_another_general_status_with_continue_on_error() {
    // Any general status other than 0x00 and 0x1E fails every operation of
    // the packet; with continue_on_error the batch still goes on.
    let sim = SimulatedPlc::start_with_behavior(SimBehavior {
        msp_general_status: Some(0x08),
        ..SimBehavior::default()
    })
    .await;
    let mut client = batch_client(&sim, true).await;

    let results = client
        .execute_batch(&[
            BatchOperation::Read {
                tag_name: "DINT_TAG".to_string(),
            },
            BatchOperation::Read {
                tag_name: "REAL_TAG".to_string(),
            },
        ])
        .await
        .expect("batch");

    assert_eq!(results.len(), 2);
    for result in &results {
        let error = result.result.as_ref().expect_err("packet failure");
        assert!(error.to_string().contains("0x08"), "{error}");
    }
}

#[tokio::test]
async fn batch_stops_on_another_general_status_without_continue_on_error() {
    let sim = SimulatedPlc::start_with_behavior(SimBehavior {
        msp_general_status: Some(0x08),
        ..SimBehavior::default()
    })
    .await;
    let mut client = batch_client(&sim, false).await;

    let error = client
        .execute_batch(&[
            BatchOperation::Read {
                tag_name: "DINT_TAG".to_string(),
            },
            BatchOperation::Write {
                tag_name: "DINT_TAG".to_string(),
                value: PlcValue::Dint(4242),
            },
        ])
        .await
        .expect_err("the failed packet stops the batch");

    assert!(error.to_string().contains("0x08"), "{error}");
    assert_eq!(sim.write_count("DINT_TAG"), 0, "the write was not sent");
}

#[tokio::test]
async fn batch_string_write_failure_in_a_0x1e_packet_keeps_its_message_without_continue_on_error() {
    let sim = SimulatedPlc::start_with_behavior(SimBehavior {
        fail_write_tags: vec!["STRING_TAG".to_string()],
        ..SimBehavior::default()
    })
    .await;
    let mut client = batch_client(&sim, false).await;

    let error = client
        .execute_batch(&[BatchOperation::Write {
            tag_name: "STRING_TAG".to_string(),
            value: PlcValue::String("Rejected".to_string()),
        }])
        .await
        .expect_err("the 0x1E packet stops the batch");

    assert!(
        error.to_string().contains("batched STRING write failed"),
        "{error}"
    );
}

#[tokio::test]
async fn batch_string_write_failure_in_a_0x1e_packet_is_isolated_with_continue_on_error() {
    let sim = SimulatedPlc::start_with_behavior(SimBehavior {
        fail_write_tags: vec!["STRING_TAG".to_string()],
        ..SimBehavior::default()
    })
    .await;
    let mut client = batch_client(&sim, true).await;

    let results = client
        .execute_batch(&[
            BatchOperation::Write {
                tag_name: "STRING_TAG".to_string(),
                value: PlcValue::String("Rejected".to_string()),
            },
            BatchOperation::Write {
                tag_name: "DINT_TAG".to_string(),
                value: PlcValue::Dint(4242),
            },
        ])
        .await
        .expect("batch");

    assert_eq!(results.len(), 2);
    assert!(results[0].result.is_err(), "{:?}", results[0].result);
    assert!(results[1].result.is_ok(), "{:?}", results[1].result);
    assert_eq!(
        client.read_tag("DINT_TAG").await.expect("read back"),
        PlcValue::Dint(4242)
    );
}

#[tokio::test]
async fn batch_bool_writes_to_the_same_dword_all_land() {
    // BOOL_ARRAY[i] starts true when i % 3 == 0. Several bit writes in one batch
    // that share a packed DWORD must all take effect, not only the last one.
    let sim = SimulatedPlc::start().await;
    let addr = format!("{}", sim.address);
    let mut client = EipClient::connect(&addr).await.expect("connect");

    let writes = [
        (1, true),
        (2, true),
        (3, false),
        (4, true),
        (33, true),
        (36, false),
    ];
    let mut operations: Vec<BatchOperation> = writes
        .iter()
        .map(|&(index, value)| BatchOperation::Write {
            tag_name: format!("BOOL_ARRAY[{index}]"),
            value: PlcValue::Bool(value),
        })
        .collect();
    // An unrelated write in the middle must not make later bits forget earlier ones.
    operations.insert(
        2,
        BatchOperation::Write {
            tag_name: "DINT_TAG".to_string(),
            value: PlcValue::Dint(7),
        },
    );
    for result in client.execute_batch(&operations).await.expect("batch") {
        assert!(result.result.is_ok(), "{result:?}");
    }
    // Kind probe plus one DWORD read per distinct DWORD (2), not one per bit;
    // six writes, each carrying the cumulative DWORD.
    assert_eq!(sim.read_count("BOOL_ARRAY"), 3);
    assert_eq!(sim.write_count("BOOL_ARRAY"), 6);

    for index in 0..40u32 {
        let expected = writes
            .iter()
            .find(|&&(written, _)| written == index)
            .map_or(index % 3 == 0, |&(_, value)| value);
        assert_eq!(
            client
                .read_tag(&format!("BOOL_ARRAY[{index}]"))
                .await
                .expect("read back"),
            PlcValue::Bool(expected),
            "BOOL_ARRAY[{index}]"
        );
    }
}

#[tokio::test]
async fn batch_bool_writes_to_one_dword_combine_across_name_spellings() {
    // Logix names ignore case: BOOL_ARRAY and bool_array are one array, so
    // these whole-DWORD writes must build on each other. Bits 1, 2 and 4 start
    // false (BOOL_ARRAY[i] starts true when i % 3 == 0).
    let sim = SimulatedPlc::start().await;
    let addr = format!("{}", sim.address);
    let mut client = EipClient::connect(&addr).await.expect("connect");

    let operations: Vec<BatchOperation> = [("BOOL_ARRAY", 1), ("bool_array", 2), ("Bool_Array", 4)]
        .iter()
        .map(|(name, index)| BatchOperation::Write {
            tag_name: format!("{name}[{index}]"),
            value: PlcValue::Bool(true),
        })
        .collect();
    for result in client.execute_batch(&operations).await.expect("batch") {
        assert!(result.result.is_ok(), "{result:?}");
    }

    for index in 0..32u32 {
        let expected = index % 3 == 0 || [1, 2, 4].contains(&index);
        assert_eq!(
            client
                .read_tag(&format!("BOOL_ARRAY[{index}]"))
                .await
                .expect("read back"),
            PlcValue::Bool(expected),
            "BOOL_ARRAY[{index}]"
        );
    }
}

/// Runs one batch that sets packed BOOL bits to true, with the simulator
/// rejecting the writes of the `rejected` names (positions in `names`), and
/// checks every result against the bits read back afterwards. `names` are the
/// element paths of BOOL_ARRAY; every bit starts false.
///
/// Holds whatever general status the controller gives a packet with a failed
/// service: with continue_on_error off, a `0x1E` reply may stop the batch, and
/// then no rejected bit may be set either.
async fn check_bool_batch_with_rejections(
    names: &[&str],
    rejected: &[usize],
    extra: &[(usize, BatchOperation)],
) {
    for (max_operations_per_packet, optimize_packet_packing, continue_on_error) in BOOL_BATCH_MODES
    {
        let mode = format!(
            "max_ops={max_operations_per_packet} optimize={optimize_packet_packing} \
             continue={continue_on_error}"
        );
        let sim = SimulatedPlc::start_with_behavior(SimBehavior {
            fail_write_once_on_counts: rejected
                .iter()
                .map(|position| ("BOOL_ARRAY".to_string(), position + 1))
                .collect(),
            ..SimBehavior::default()
        })
        .await;
        let mut client = EipClient::connect(&format!("{}", sim.address))
            .await
            .expect("connect");
        client.configure_batch_operations(BatchConfig {
            max_operations_per_packet,
            continue_on_error,
            optimize_packet_packing,
            ..BatchConfig::default()
        });
        for name in names {
            assert_eq!(
                client.read_tag(name).await.expect("start value"),
                PlcValue::Bool(false),
                "{name} starts false"
            );
        }

        let mut operations: Vec<BatchOperation> = names
            .iter()
            .map(|name| BatchOperation::Write {
                tag_name: (*name).to_string(),
                value: PlcValue::Bool(true),
            })
            .collect();
        for (position, operation) in extra {
            operations.insert(*position, operation.clone());
        }
        let outcome = client.execute_batch(&operations).await;

        let mut read_back = Vec::new();
        for name in names {
            read_back.push(client.read_tag(name).await.expect("read back") == PlcValue::Bool(true));
        }
        for position in rejected {
            assert!(
                !read_back[*position],
                "rejected bit {position} stays false, {mode}"
            );
        }
        match outcome {
            Ok(results) => {
                assert_eq!(results.len(), operations.len(), "{mode}");
                let accepted: Vec<bool> = results
                    .iter()
                    .filter(|result| {
                        matches!(
                            &result.operation,
                            BatchOperation::Write {
                                value: PlcValue::Bool(_),
                                ..
                            }
                        )
                    })
                    .map(|result| result.result.is_ok())
                    .collect();
                let expected: Vec<bool> = (0..names.len())
                    .map(|position| !rejected.contains(&position))
                    .collect();
                assert_eq!(accepted, expected, "{mode}");
                assert_eq!(read_back, accepted, "results match the controller, {mode}");
            }
            Err(error) => assert!(
                !continue_on_error,
                "only a batch without continue_on_error may stop: {error}, {mode}"
            ),
        }
    }
}

/// Every packing mode the batch can use for the same operations:
/// (max_operations_per_packet, optimize_packet_packing, continue_on_error).
const BOOL_BATCH_MODES: [(usize, bool, bool); 8] = [
    (1, false, true),
    (2, false, true),
    (1, true, true),
    (2, true, true),
    (1, false, false),
    (2, false, false),
    (1, true, false),
    (2, true, false),
];

#[tokio::test]
async fn rejected_bool_write_is_not_replayed_by_a_later_write_to_the_same_dword() {
    check_bool_batch_with_rejections(&["BOOL_ARRAY[1]", "BOOL_ARRAY[2]"], &[0], &[]).await;
}

#[tokio::test]
async fn bool_write_after_an_accepted_one_can_be_rejected_alone() {
    check_bool_batch_with_rejections(&["BOOL_ARRAY[1]", "BOOL_ARRAY[2]"], &[1], &[]).await;
}

#[tokio::test]
async fn rejected_middle_bool_write_is_not_replayed_by_the_next() {
    check_bool_batch_with_rejections(
        &["BOOL_ARRAY[1]", "BOOL_ARRAY[2]", "BOOL_ARRAY[4]"],
        &[1],
        &[],
    )
    .await;
}

#[tokio::test]
async fn rejected_bool_write_is_not_replayed_across_name_spellings() {
    check_bool_batch_with_rejections(
        &["bool_array[1]", "BOOL_ARRAY[2]", "Bool_Array[4]"],
        &[0],
        &[],
    )
    .await;
}

#[tokio::test]
async fn rejected_bool_write_is_not_replayed_across_other_operations() {
    // An unrelated write and a read of the same DWORD between the two bit
    // writes.
    check_bool_batch_with_rejections(
        &["BOOL_ARRAY[1]", "BOOL_ARRAY[2]"],
        &[0],
        &[
            (
                1,
                BatchOperation::Write {
                    tag_name: "DINT_TAG".to_string(),
                    value: PlcValue::Dint(7),
                },
            ),
            (
                2,
                BatchOperation::Read {
                    tag_name: "BOOL_ARRAY[1]".to_string(),
                },
            ),
        ],
    )
    .await;
}

#[tokio::test]
async fn unsent_dependent_bool_write_keeps_its_own_error_when_its_packet_fails() {
    // The second write depends on the rejected first one; its reread fails,
    // so it is never sent. Whether or not it would have shared a packet with
    // the DINT write, whose packet fails as a whole, it reports its own
    // reread failure, not the packet's error.
    let mut unsent_errors = Vec::new();
    for max_operations_per_packet in [1, 2] {
        let sim = SimulatedPlc::start_with_behavior(SimBehavior {
            fail_write_once_on_counts: vec![("BOOL_ARRAY".to_string(), 1)],
            fail_read_once_on_counts: vec![("BOOL_ARRAY".to_string(), 3)],
            msp_general_status: Some(0x08),
            ..SimBehavior::default()
        })
        .await;
        let mut client = EipClient::connect(&format!("{}", sim.address))
            .await
            .expect("connect");
        client.configure_batch_operations(BatchConfig {
            max_operations_per_packet,
            continue_on_error: true,
            optimize_packet_packing: false,
            ..BatchConfig::default()
        });

        let results = client
            .execute_batch(&[
                BatchOperation::Write {
                    tag_name: "BOOL_ARRAY[1]".to_string(),
                    value: PlcValue::Bool(true),
                },
                BatchOperation::Write {
                    tag_name: "BOOL_ARRAY[2]".to_string(),
                    value: PlcValue::Bool(true),
                },
                BatchOperation::Write {
                    tag_name: "DINT_TAG".to_string(),
                    value: PlcValue::Dint(7),
                },
            ])
            .await
            .expect("batch");

        let mode = format!("max_ops={max_operations_per_packet}");
        assert_eq!(
            sim.write_count("BOOL_ARRAY"),
            1,
            "one BOOL write sent, {mode}"
        );
        assert_eq!(sim.write_count("DINT_TAG"), 1, "{mode}");
        assert!(
            matches!(results[0].result, Err(BatchError::NetworkError(_))),
            "{:?}, {mode}",
            results[0].result
        );
        match &results[1].result {
            Err(BatchError::Other(message)) => unsent_errors.push(message.clone()),
            other => panic!("unsent write: {other:?}, {mode}"),
        }
        assert!(
            matches!(results[2].result, Err(BatchError::NetworkError(_))),
            "{:?}, {mode}",
            results[2].result
        );
    }
    assert_eq!(
        unsent_errors[0], unsent_errors[1],
        "same error at both limits"
    );
}

#[tokio::test]
async fn dependent_bool_write_is_not_sent_when_its_reread_fails() {
    // The first write is rejected, so the second must reread the DWORD when
    // it is sent; that read fails too. The second write is never sent.
    for continue_on_error in [true, false] {
        for max_operations_per_packet in [1, 2] {
            // Reads of BOOL_ARRAY: the kind probe, the DWORD read that
            // prepares the first write, then the reread of the second.
            let sim = SimulatedPlc::start_with_behavior(SimBehavior {
                fail_write_once_on_counts: vec![("BOOL_ARRAY".to_string(), 1)],
                fail_read_once_on_counts: vec![("BOOL_ARRAY".to_string(), 3)],
                ..SimBehavior::default()
            })
            .await;
            let mut client = EipClient::connect(&format!("{}", sim.address))
                .await
                .expect("connect");
            client.configure_batch_operations(BatchConfig {
                max_operations_per_packet,
                continue_on_error,
                optimize_packet_packing: false,
                ..BatchConfig::default()
            });

            let outcome = client
                .execute_batch(&[
                    BatchOperation::Write {
                        tag_name: "BOOL_ARRAY[1]".to_string(),
                        value: PlcValue::Bool(true),
                    },
                    BatchOperation::Write {
                        tag_name: "BOOL_ARRAY[2]".to_string(),
                        value: PlcValue::Bool(true),
                    },
                ])
                .await;

            let mode = format!("max_ops={max_operations_per_packet} continue={continue_on_error}");
            // A controller that answers the rejection with 0x1E stops a batch
            // without continue_on_error before the reread.
            let reads = sim.read_count("BOOL_ARRAY");
            if continue_on_error {
                assert_eq!(reads, 3, "{mode}");
            } else {
                assert!(matches!(reads, 2 | 3), "{reads} reads, {mode}");
            }
            assert_eq!(
                sim.write_count("BOOL_ARRAY"),
                1,
                "only the first write was sent, {mode}"
            );
            match outcome {
                Ok(results) => {
                    assert!(continue_on_error, "{mode}");
                    assert!(results[0].result.is_err(), "{mode}");
                    assert!(results[1].result.is_err(), "{mode}");
                }
                Err(_) => assert!(!continue_on_error, "{mode}"),
            }
            for name in ["BOOL_ARRAY[1]", "BOOL_ARRAY[2]"] {
                // When the batch stopped before the reread, the injected read
                // failure lands on this first readback: read again.
                let value = match client.read_tag(name).await {
                    Ok(value) => value,
                    Err(_) => client.read_tag(name).await.expect("read back"),
                };
                assert_eq!(value, PlcValue::Bool(false), "{name}, {mode}");
            }
        }
    }
}

#[tokio::test]
async fn simulated_plc_get_tag_attributes_known_tag() {
    let sim = SimulatedPlc::start().await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");
    let attrs = client
        .get_tag_attributes("DINT_ARRAY")
        .await
        .expect("attributes");

    assert_eq!(attrs.name, "DINT_ARRAY");
    assert_eq!(attrs.data_type, 0x00C4);
    assert_eq!(attrs.data_type_name, "DINT");
    assert_eq!(attrs.template_instance_id, Some(16));
}

// A positive-path fallback test (proving get_tag_attributes/get_udt_definition
// actually recover a real tag's attributes via discovery, not just fail
// gracefully) is intentionally not included here: the simulator has no
// CIP service 0x55 (Get Instance Attribute List) handler, so
// discover_tags_detailed()/discover_program_tags() cannot succeed against
// SimulatedPlc at all yet - a pre-existing gap, not something introduced by
// this fallback. The positive path is proven against real hardware instead
// (see docs/agents/tasks/CODEX-BJ-get-tag-attributes-path-segment-error.md
// and the dated validation record). This test only proves the fallback is
// actually attempted and that a genuinely-missing tag still fails cleanly
// afterward, which the simulator's existing (non-0x55) plumbing supports.
#[tokio::test]
async fn simulated_plc_get_tag_attributes_unknown_tag_still_fails_after_discovery_fallback() {
    let sim = SimulatedPlc::start_with_behavior(SimBehavior {
        reject_get_attribute_list: true,
        ..SimBehavior::default()
    })
    .await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");
    let err = client.get_tag_attributes("MISSING_TAG").await.unwrap_err();

    match err {
        EtherNetIpError::Protocol(message) => assert!(
            message.contains("discovery fallback also failed"),
            "unexpected error message: {message}"
        ),
        other => panic!("expected Protocol error for unknown tag attributes, got: {other:?}"),
    }
}

#[tokio::test]
async fn simulated_plc_get_tag_attributes_unknown_tag_returns_error() {
    let sim = SimulatedPlc::start().await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");
    let err = client.get_tag_attributes("MISSING_TAG").await.unwrap_err();

    match err {
        EtherNetIpError::Protocol(message) => assert!(
            message.contains("Get Attribute List") && message.contains("Path segment"),
            "unexpected error message: {message}"
        ),
        other => panic!("expected Protocol error for unknown tag attributes, got: {other:?}"),
    }
}

#[tokio::test]
async fn read_bit_invalid_index_returns_error() {
    let sim = SimulatedPlc::start().await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");
    let err = client.read_bit("DINT_TAG", 32).await.unwrap_err();
    match &err {
        EtherNetIpError::Protocol(msg) => assert!(
            msg.contains("0..32"),
            "expected bit index message, got: {}",
            msg
        ),
        other => panic!("expected Protocol error for bit_index 32, got: {:?}", other),
    }
}

#[tokio::test]
async fn simulated_plc_read_bit_write_bit() {
    let sim = SimulatedPlc::start().await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");
    // DINT_TAG is 1234; bit 0 is 0, bit 1 is 1, bit 2 is 0, etc.
    let bit0 = client.read_bit("DINT_TAG", 0).await.expect("read bit 0");
    assert!(!bit0);
    let bit1 = client.read_bit("DINT_TAG", 1).await.expect("read bit 1");
    assert!(bit1);

    client
        .write_bit("DINT_TAG", 0, true)
        .await
        .expect("write bit 0");
    let bit0_after = client
        .read_bit("DINT_TAG", 0)
        .await
        .expect("read bit 0 after write");
    assert!(bit0_after);
}

#[tokio::test]
async fn simulated_plc_timeout_failure_mode() {
    let sim = SimulatedPlc::start_with_behavior(SimBehavior {
        drop_send_rr_response_after: Some(2),
        ..Default::default()
    })
    .await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");
    let err = client.read_tag("DINT_TAG").await.unwrap_err();

    match err {
        EtherNetIpError::Timeout(duration) => {
            assert_eq!(duration, std::time::Duration::from_secs(10));
        }
        other => panic!("expected timeout error, got: {:?}", other),
    }

    let next_err = client.read_tag("REAL_TAG").await.unwrap_err();
    assert!(
        matches!(next_err, EtherNetIpError::ConnectionLost(_)),
        "expected poisoned connection to fail fast, got: {next_err:?}"
    );
}

#[tokio::test]
async fn simulated_plc_sender_context_mismatch_poisons_connection() {
    let sim = SimulatedPlc::start_with_behavior(SimBehavior {
        corrupt_sender_context_after: Some(2),
        ..Default::default()
    })
    .await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");
    let err = client.read_tag("DINT_TAG").await.unwrap_err();

    match err {
        EtherNetIpError::Protocol(message) => assert!(
            message.contains("sender_context mismatch"),
            "unexpected protocol error: {message}"
        ),
        other => panic!("expected sender_context Protocol error, got: {other:?}"),
    }

    let next_err = client.read_tag("REAL_TAG").await.unwrap_err();
    assert!(
        matches!(next_err, EtherNetIpError::ConnectionLost(_)),
        "expected mismatched context to poison connection, got: {next_err:?}"
    );
}

#[tokio::test]
async fn simulated_plc_manual_reconnect_after_disconnect() {
    let sim = SimulatedPlc::start_with_behavior(SimBehavior {
        disconnect_on_send_rr_after: Some(3),
        ..Default::default()
    })
    .await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");

    let first = client.read_tag("DINT_TAG").await.expect("first read");
    assert_eq!(first, PlcValue::Dint(1234));

    let err = client.read_tag("DINT_TAG").await.unwrap_err();
    assert!(
        matches!(err, EtherNetIpError::Io(_) | EtherNetIpError::Timeout(_)),
        "expected transport-level failure after forced disconnect, got: {err:?}"
    );

    // Industrial clients commonly recover by reconnecting after transport loss.
    let mut reconnected = EipClient::connect(&addr).await.expect("reconnect");
    let value = reconnected
        .read_tag("DINT_TAG")
        .await
        .expect("read after reconnect");
    assert_eq!(value, PlcValue::Dint(1234));
}

#[tokio::test]
async fn simulated_plc_partial_batch_failures_are_isolated() {
    let sim = SimulatedPlc::start_with_behavior(SimBehavior {
        fail_read_tags: vec!["FAIL_TAG".to_string()],
        ..Default::default()
    })
    .await;
    let addr = format!("{}", sim.address);

    let mut client = EipClient::connect(&addr).await.expect("connect");
    let results = client
        .read_tags_batch(&["DINT_TAG", "FAIL_TAG"])
        .await
        .expect("batch read should complete with per-op results");

    assert_eq!(results.len(), 2);
    assert_eq!(results[0].0, "DINT_TAG");
    assert_eq!(results[1].0, "FAIL_TAG");

    match &results[0].1 {
        Ok(PlcValue::Dint(value)) => assert_eq!(*value, 1234),
        other => panic!("expected successful DINT read, got: {:?}", other),
    }

    match &results[1].1 {
        Err(BatchError::CipError { status, .. }) => {
            assert_eq!(*status, 0x04);
        }
        other => panic!("expected CIP error for failed tag, got: {:?}", other),
    }
}
