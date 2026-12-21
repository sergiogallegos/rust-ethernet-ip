use super::EipClient;
use crate::batch::{BatchConfig, BatchError, BatchOperation, BatchResult};
use crate::protocol::values;
use crate::types::PlcValue;
use std::collections::HashMap;
use tokio::time::Instant;

/// Multiple Service Packet general status when an embedded service failed.
const CIP_STATUS_EMBEDDED_SERVICE_ERROR: u8 = 0x1E;

/// A packed BOOL DWORD of a batch: array path (ASCII-lowercased: Logix names
/// ignore case) and DWORD index.
type BoolDwordKey = (String, u32);

/// Packed BOOL DWORD values the controller confirmed during the batch: the
/// value of each accepted bit write. A later bit write to the same DWORD
/// builds on it instead of rereading the controller.
type PendingBoolDwords = HashMap<BoolDwordKey, u32>;

/// True when a write to one path may change the data at the other: the same
/// tag, one of its elements or members, or a structure that contains it.
/// Both paths are ASCII-lowercased.
fn paths_overlap(a: &str, b: &str) -> bool {
    let contains = |outer: &str, inner: &str| {
        inner == outer
            || inner
                .strip_prefix(outer)
                .is_some_and(|rest| rest.starts_with('[') || rest.starts_with('.'))
    };
    contains(a, b) || contains(b, a)
}

/// Drops confirmed DWORDs of any array that a write to `tag_name` may touch
/// (the array itself, one of its elements, or a structure that contains it),
/// so a later bit write rereads the controller.
fn forget_overlapping_dwords(pending_dwords: &mut PendingBoolDwords, tag_name: &str) {
    let tag_name = tag_name.to_ascii_lowercase();
    pending_dwords.retain(|(array_path, _), _| !paths_overlap(array_path, &tag_name));
}

/// Sets or clears one bit of a packed BOOL DWORD.
fn with_bit(dword: u32, bit_index: u32, bit_value: bool) -> u32 {
    if bit_value {
        dword | (1u32 << bit_index)
    } else {
        dword & !(1u32 << bit_index)
    }
}

/// Writes already planned earlier in the same batch, used while preparing it.
#[derive(Default)]
struct BatchWritePlan {
    /// DWORDs that an earlier packed BOOL bit write changes.
    bool_dwords: std::collections::HashSet<BoolDwordKey>,
    /// Lowercased paths of earlier writes that are not packed bit writes.
    plain_writes: Vec<String>,
}

impl BatchWritePlan {
    /// True when an earlier write of the batch may change this DWORD.
    fn touches(&self, key: &BoolDwordKey) -> bool {
        self.bool_dwords.contains(key)
            || self
                .plain_writes
                .iter()
                .any(|path| paths_overlap(path, &key.0))
    }
}

/// A packed BOOL element write in a batch. It writes the whole DWORD that
/// holds the bit.
#[derive(Clone)]
struct PackedBoolWrite {
    base_name: String,
    key: BoolDwordKey,
    bit_index: u32,
    bit_value: bool,
    /// The DWORD the request writes.
    dword: u32,
    /// An earlier write of the batch may change the same DWORD. The write is
    /// sent in a later packet than that write, and its DWORD is rebuilt when
    /// it is sent, from the value the controller confirmed, or reread when
    /// the earlier write failed. A rejected bit is never written again.
    dependent: bool,
}

#[derive(Clone)]
struct PreparedBatchOperation {
    operation: BatchOperation,
    service_request: Vec<u8>,
    array_classification: Option<PreparedArrayClassification>,
    /// Set for a packed BOOL element write.
    packed_bool_write: Option<PackedBoolWrite>,
    /// Lowercased tag path of any other write.
    plain_write_path: Option<String>,
}

impl PreparedBatchOperation {
    /// True when this operation must be sent in a later packet than `earlier`,
    /// because its DWORD depends on the controller's reply to `earlier`.
    fn depends_on(&self, earlier: &PreparedBatchOperation) -> bool {
        let Some(write) = self.packed_bool_write.as_ref().filter(|w| w.dependent) else {
            return false;
        };
        earlier
            .packed_bool_write
            .as_ref()
            .is_some_and(|other| other.key == write.key)
            || earlier
                .plain_write_path
                .as_ref()
                .is_some_and(|path| paths_overlap(path, &write.key.0))
    }
}

#[derive(Clone)]
struct PreparedArrayClassification {
    array_path: String,
    is_packed_bool: bool,
    generation: u64,
}

impl EipClient {
    // =========================================================================
    // BATCH OPERATIONS IMPLEMENTATION
    // =========================================================================

    /// Executes a batch of read and write operations
    ///
    /// This is the main entry point for batch operations. It takes a slice of
    /// `BatchOperation` items and executes them efficiently by grouping them
    /// into optimal CIP packets based on the current `BatchConfig`.
    ///
    /// # Arguments
    ///
    /// * `operations` - A slice of operations to execute
    ///
    /// # Returns
    ///
    /// A vector of [`BatchResult`] items, one per executed operation.
    ///
    /// When `optimize_packet_packing` is enabled, operations may be regrouped
    /// by type for execution, so result order is not guaranteed to match the
    /// original mixed-operation input order. Use [`BatchResult::operation`] to
    /// correlate each result.
    ///
    /// # Performance
    ///
    /// Batch execution primarily reduces round trips by combining multiple
    /// operations into fewer requests. Observed throughput varies significantly
    /// between simulator and real hardware, and also depends on packet sizing,
    /// controller model, route path, and tag mix.
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use rust_ethernet_ip::{EipClient, BatchOperation, PlcValue};
    ///
    /// #[tokio::main]
    /// async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    ///     let mut client = EipClient::connect("192.168.1.100:44818").await?;
    ///
    ///     let operations = vec![
    ///         BatchOperation::Read { tag_name: "Motor1_Speed".to_string() },
    ///         BatchOperation::Read { tag_name: "Motor2_Speed".to_string() },
    ///         BatchOperation::Write {
    ///             tag_name: "SetPoint".to_string(),
    ///             value: PlcValue::Dint(1500)
    ///         },
    ///     ];
    ///
    ///     let results = client.execute_batch(&operations).await?;
    ///
    ///     for result in results {
    ///         match result.result {
    ///             Ok(Some(value)) => println!("Read value: {:?}", value),
    ///             Ok(None) => println!("Write successful"),
    ///             Err(e) => println!("Operation failed: {}", e),
    ///         }
    ///     }
    ///
    ///     Ok(())
    /// }
    /// ```
    pub async fn execute_batch(
        &mut self,
        operations: &[BatchOperation],
    ) -> crate::error::Result<Vec<BatchResult>> {
        if operations.is_empty() {
            return Ok(Vec::new());
        }

        let start_time = Instant::now();
        tracing::debug!(
            "[BATCH] Starting batch execution with {} operations",
            operations.len()
        );

        // Group operations based on configuration
        let operation_groups = if self.batch_config.optimize_packet_packing {
            self.optimize_operation_groups(operations).await?
        } else {
            self.sequential_operation_groups(operations).await?
        };

        let mut all_results = Vec::with_capacity(operations.len());
        let mut confirmed_bool_dwords = PendingBoolDwords::new();

        // Execute each group
        for (group_index, mut group) in operation_groups.into_iter().enumerate() {
            tracing::debug!(
                "[BATCH] Processing group {} with {} operations",
                group_index + 1,
                group.len()
            );

            let mut finalize_errors = self
                .finalize_dependent_bool_writes(&mut group, &confirmed_bool_dwords)
                .await;
            if !self.batch_config.continue_on_error
                && let Some(error) = finalize_errors.iter_mut().find_map(Option::take)
            {
                return Err(error);
            }
            let sendable: Vec<PreparedBatchOperation> = group
                .iter()
                .zip(&finalize_errors)
                .filter(|(_, error)| error.is_none())
                .map(|(operation, _)| operation.clone())
                .collect();
            let sent = if sendable.is_empty() {
                Ok(Vec::new())
            } else {
                self.execute_operation_group(&sendable).await
            };

            match sent {
                Ok(sent_results) => {
                    let mut sent_results = sent_results.into_iter();
                    let group_results: Vec<BatchResult> = group
                        .iter()
                        .zip(finalize_errors)
                        .map(|(operation, error)| match error {
                            Some(error) => BatchResult {
                                operation: operation.operation.clone(),
                                result: Err(BatchError::Other(error.to_string())),
                                execution_time_us: 0,
                            },
                            None => sent_results.next().unwrap_or_else(|| BatchResult {
                                operation: operation.operation.clone(),
                                result: Err(BatchError::Other(
                                    "Missing result from response".to_string(),
                                )),
                                execution_time_us: 0,
                            }),
                        })
                        .collect();
                    Self::record_bool_write_outcomes(&mut confirmed_bool_dwords, &group, |i| {
                        group_results[i].result.is_ok()
                    });
                    all_results.extend(group_results);
                }
                Err(e) => {
                    Self::record_bool_write_outcomes(&mut confirmed_bool_dwords, &group, |_| false);
                    if !self.batch_config.continue_on_error {
                        return Err(e);
                    }

                    // The packet error belongs to the operations that were sent;
                    // an operation held back by its own preparation failure keeps
                    // that failure, whatever happened to the rest of its group.
                    for (op, error) in group.iter().zip(finalize_errors) {
                        let result = match error {
                            Some(error) => BatchError::Other(error.to_string()),
                            None => BatchError::NetworkError(e.to_string()),
                        };
                        all_results.push(BatchResult {
                            operation: op.operation.clone(),
                            result: Err(result),
                            execution_time_us: 0,
                        });
                    }
                }
            }
        }

        let total_time = start_time.elapsed();
        tracing::info!(
            "[BATCH] Completed batch execution in {:?} - {} operations processed",
            total_time,
            all_results.len()
        );

        Ok(all_results)
    }

    /// Reads multiple tags in a single batch operation
    ///
    /// This is a convenience method for read-only batch operations.
    /// It's optimized for reading many tags at once.
    ///
    /// # Arguments
    ///
    /// * `tag_names` - A slice of tag names to read
    ///
    /// # Returns
    ///
    /// A vector of tuples containing `(tag_name, result)` pairs
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use rust_ethernet_ip::EipClient;
    ///
    /// #[tokio::main]
    /// async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    ///     let mut client = EipClient::connect("192.168.1.100:44818").await?;
    ///
    ///     let tags = ["Motor1_Speed", "Motor2_Speed", "Temperature", "Pressure"];
    ///     let results = client.read_tags_batch(&tags).await?;
    ///
    ///     for (tag_name, result) in results {
    ///         match result {
    ///             Ok(value) => println!("{}: {:?}", tag_name, value),
    ///             Err(e) => println!("{}: Error - {}", tag_name, e),
    ///         }
    ///     }
    ///
    ///     Ok(())
    /// }
    /// ```
    pub async fn read_tags_batch(
        &mut self,
        tag_names: &[&str],
    ) -> crate::error::Result<Vec<(String, std::result::Result<PlcValue, BatchError>)>> {
        let operations: Vec<BatchOperation> = tag_names
            .iter()
            .map(|&name| BatchOperation::Read {
                tag_name: name.to_string(),
            })
            .collect();

        let results = self.execute_batch(&operations).await?;

        Ok(results
            .into_iter()
            .map(|result| {
                let tag_name = match &result.operation {
                    BatchOperation::Read { tag_name } => tag_name.clone(),
                    BatchOperation::Write { tag_name, .. } => {
                        return (
                            tag_name.clone(),
                            Err(BatchError::Other(
                                "Internal batch error: write result returned from read-only helper"
                                    .to_string(),
                            )),
                        );
                    }
                };

                let value_result = match result.result {
                    Ok(Some(value)) => Ok(value),
                    Ok(None) => Err(BatchError::Other(
                        "Unexpected None result for read operation".to_string(),
                    )),
                    Err(e) => Err(e),
                };

                (tag_name, value_result)
            })
            .collect())
    }

    /// Writes multiple tag values in a single batch operation
    ///
    /// This is a convenience method for write-only batch operations.
    /// It's optimized for writing many values at once.
    ///
    /// # Arguments
    ///
    /// * `tag_values` - A slice of `(tag_name, value)` tuples to write
    ///
    /// # Returns
    ///
    /// A vector of tuples containing `(tag_name, result)` pairs
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use rust_ethernet_ip::{EipClient, PlcValue};
    ///
    /// #[tokio::main]
    /// async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    ///     let mut client = EipClient::connect("192.168.1.100:44818").await?;
    ///
    ///     let writes = vec![
    ///         ("SetPoint1", PlcValue::Bool(true)),
    ///         ("SetPoint2", PlcValue::Dint(2000)),
    ///         ("EnableFlag", PlcValue::Bool(true)),
    ///     ];
    ///
    ///     let results = client.write_tags_batch(&writes).await?;
    ///
    ///     for (tag_name, result) in results {
    ///         match result {
    ///             Ok(_) => println!("{}: Write successful", tag_name),
    ///             Err(e) => println!("{}: Write failed - {}", tag_name, e),
    ///         }
    ///     }
    ///
    ///     Ok(())
    /// }
    /// ```
    pub async fn write_tags_batch(
        &mut self,
        tag_values: &[(&str, PlcValue)],
    ) -> crate::error::Result<Vec<(String, std::result::Result<(), BatchError>)>> {
        let operations: Vec<BatchOperation> = tag_values
            .iter()
            .map(|(name, value)| BatchOperation::Write {
                tag_name: name.to_string(),
                value: value.clone(),
            })
            .collect();

        let results = self.execute_batch(&operations).await?;

        Ok(results
            .into_iter()
            .map(|result| {
                let tag_name = match &result.operation {
                    BatchOperation::Write { tag_name, .. } => tag_name.clone(),
                    BatchOperation::Read { tag_name } => {
                        return (
                            tag_name.clone(),
                            Err(BatchError::Other(
                                "Internal batch error: read result returned from write-only helper"
                                    .to_string(),
                            )),
                        );
                    }
                };

                let write_result = match result.result {
                    Ok(None) => Ok(()),
                    Ok(Some(_)) => Err(BatchError::Other(
                        "Unexpected value result for write operation".to_string(),
                    )),
                    Err(e) => Err(e),
                };

                (tag_name, write_result)
            })
            .collect())
    }

    /// Configures batch operation settings
    ///
    /// This method allows fine-tuning of batch operation behavior,
    /// including performance optimizations and error handling.
    ///
    /// # Arguments
    ///
    /// * `config` - The new batch configuration to use
    ///
    /// # Examples
    ///
    /// ```rust,no_run
    /// use rust_ethernet_ip::{EipClient, BatchConfig};
    ///
    /// #[tokio::main]
    /// async fn main() -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    ///     let mut client = EipClient::connect("192.168.1.100:44818").await?;
    ///
    ///     let config = BatchConfig {
    ///         max_operations_per_packet: 50,
    ///         max_packet_size: 1500,
    ///         packet_timeout_ms: 5000,
    ///         continue_on_error: false,
    ///         optimize_packet_packing: true,
    ///     };
    ///
    ///     client.configure_batch_operations(config);
    ///
    ///     Ok(())
    /// }
    /// ```
    pub fn configure_batch_operations(&mut self, config: BatchConfig) {
        self.batch_config = config;
        tracing::debug!(
            "[BATCH] Updated batch configuration: max_ops={}, max_size={}, timeout={}ms",
            self.batch_config.max_operations_per_packet,
            self.batch_config.max_packet_size,
            self.batch_config.packet_timeout_ms
        );
    }

    /// Gets current batch operation configuration
    pub fn get_batch_config(&self) -> &BatchConfig {
        &self.batch_config
    }

    // =========================================================================
    // INTERNAL BATCH OPERATION HELPERS
    // =========================================================================

    /// Groups operations optimally for batch processing
    async fn optimize_operation_groups(
        &mut self,
        operations: &[BatchOperation],
    ) -> crate::error::Result<Vec<Vec<PreparedBatchOperation>>> {
        let mut reads = Vec::new();
        let mut writes = Vec::new();

        // Separate reads and writes
        for op in operations {
            match op {
                BatchOperation::Read { .. } => reads.push(op.clone()),
                BatchOperation::Write { .. } => writes.push(op.clone()),
            }
        }

        let mut groups = self.prepare_and_pack_operations(&reads).await?;
        groups.extend(self.prepare_and_pack_operations(&writes).await?);

        Ok(groups)
    }

    /// Groups operations sequentially (preserves order)
    async fn sequential_operation_groups(
        &mut self,
        operations: &[BatchOperation],
    ) -> crate::error::Result<Vec<Vec<PreparedBatchOperation>>> {
        self.prepare_and_pack_operations(operations).await
    }

    async fn prepare_and_pack_operations(
        &mut self,
        operations: &[BatchOperation],
    ) -> crate::error::Result<Vec<Vec<PreparedBatchOperation>>> {
        let mut prepared = Vec::with_capacity(operations.len());
        let mut plan = BatchWritePlan::default();
        for operation in operations {
            prepared.push(
                self.build_batch_service_request(operation, &mut plan)
                    .await?,
            );
        }

        Ok(self.pack_prepared_operations(prepared))
    }

    fn pack_prepared_operations(
        &self,
        operations: Vec<PreparedBatchOperation>,
    ) -> Vec<Vec<PreparedBatchOperation>> {
        let max_operations = self.batch_config.max_operations_per_packet.max(1);
        let max_packet_size = self.batch_config.max_packet_size;
        let mut groups = Vec::new();
        let mut current_group = Vec::new();

        for operation in operations {
            let exceeds_operation_count = current_group.len() >= max_operations;
            let exceeds_packet_size = !current_group.is_empty()
                && max_packet_size > 0
                && self.group_wire_len_with_candidate(&current_group, &operation) > max_packet_size;
            // The services of one packet cannot see each other's results.
            let depends_on_group = current_group
                .iter()
                .any(|earlier| operation.depends_on(earlier));

            if exceeds_operation_count || exceeds_packet_size || depends_on_group {
                groups.push(std::mem::take(&mut current_group));
            }

            current_group.push(operation);
        }

        if !current_group.is_empty() {
            groups.push(current_group);
        }

        groups
    }

    fn group_wire_len_with_candidate(
        &self,
        group: &[PreparedBatchOperation],
        candidate: &PreparedBatchOperation,
    ) -> usize {
        let service_bytes = self.group_service_bytes(group) + candidate.service_request.len();
        let operation_count = group.len() + 1;
        let msp_len = 8 + (operation_count * 2) + service_bytes;

        self.unconnected_send_len_for_embedded(msp_len)
    }

    #[cfg(test)]
    fn group_wire_len(&self, group: &[PreparedBatchOperation]) -> usize {
        let msp_len = 8 + (group.len() * 2) + self.group_service_bytes(group);
        self.unconnected_send_len_for_embedded(msp_len)
    }

    fn group_service_bytes(&self, group: &[PreparedBatchOperation]) -> usize {
        group
            .iter()
            .map(|operation| operation.service_request.len())
            .sum()
    }

    fn unconnected_send_len_for_embedded(&self, embedded_len: usize) -> usize {
        let route_path_len = self
            .route_path_snapshot()
            .map(|route_path| route_path.to_cip_bytes().len())
            .unwrap_or(0);
        let pad_len = embedded_len % 2;

        // Unconnected Send request path/timeout/message-length fields (10 bytes)
        // plus optional pad, route-size/reserved fields (2 bytes), and route path.
        12 + embedded_len + pad_len + route_path_len
    }

    /// Executes a single group of operations as a CIP Multiple Service Packet
    async fn execute_operation_group(
        &mut self,
        operations: &[PreparedBatchOperation],
    ) -> crate::error::Result<Vec<BatchResult>> {
        let start_time = Instant::now();
        let mut results = Vec::with_capacity(operations.len());

        // Build Multiple Service Packet request
        let cip_request = self.build_multiple_service_packet(operations)?;

        // Send request and get response
        let response = self.send_cip_request(&cip_request).await?;

        // Parse response and create results
        let parsed_results = self.parse_multiple_service_response(&response, operations)?;

        let execution_time = start_time.elapsed();

        // Create BatchResult objects
        for (i, operation) in operations.iter().enumerate() {
            let op_execution_time = execution_time.as_micros() as u64 / operations.len() as u64;

            let mut result = if i < parsed_results.len() {
                match &parsed_results[i] {
                    Ok(value) => Ok(value.clone()),
                    Err(e) => Err(e.clone()),
                }
            } else {
                Err(BatchError::Other(
                    "Missing result from response".to_string(),
                ))
            };

            if matches!(operation.operation, BatchOperation::Read { .. })
                && self.prepared_read_needs_schema_recovery(operation, &result)
                && let BatchOperation::Read { tag_name } = &operation.operation
            {
                if let Some(classification) = &operation.array_classification {
                    self.evict_array_type_cache_entry(&classification.array_path);
                }
                self.diagnostic_counters
                    .schema_type_contradictions
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                result = match self.read_tag_once(tag_name).await {
                    Ok(value) => {
                        self.diagnostic_counters
                            .schema_read_recoveries_succeeded
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        Ok(Some(value))
                    }
                    Err(error) => {
                        self.diagnostic_counters
                            .schema_read_recoveries_failed
                            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        Err(BatchError::Other(error.to_string()))
                    }
                };
            }

            results.push(BatchResult {
                operation: operation.operation.clone(),
                result,
                execution_time_us: op_execution_time,
            });
        }

        Ok(results)
    }

    /// Builds a CIP Multiple Service Packet request
    fn build_multiple_service_packet(
        &self,
        operations: &[PreparedBatchOperation],
    ) -> crate::error::Result<Vec<u8>> {
        let mut packet = Vec::with_capacity(8 + (operations.len() * 2));

        // Multiple Service Packet service code
        packet.push(0x0A);

        // Request path (2 bytes for class 0x02, instance 1)
        packet.push(0x02); // Path size in words
        packet.push(0x20); // Class segment
        packet.push(0x02); // Class 0x02 (Message Router)
        packet.push(0x24); // Instance segment
        packet.push(0x01); // Instance 1

        // Number of services
        packet.extend_from_slice(&(operations.len() as u16).to_le_bytes());

        // Calculate offset table
        let mut service_requests = Vec::with_capacity(operations.len());
        let mut current_offset = 2 + (operations.len() * 2); // Start after offset table

        for operation in operations {
            service_requests.push(operation.service_request.clone());
        }

        // Add offset table
        for service_request in &service_requests {
            packet.extend_from_slice(&(current_offset as u16).to_le_bytes());
            current_offset += service_request.len();
        }

        // Add service requests
        for service_request in service_requests {
            packet.extend_from_slice(&service_request);
        }

        tracing::trace!(
            "[BATCH] Built Multiple Service Packet ({} bytes, {} services)",
            packet.len(),
            operations.len()
        );

        Ok(packet)
    }

    async fn build_batch_service_request(
        &mut self,
        operation: &BatchOperation,
        plan: &mut BatchWritePlan,
    ) -> crate::error::Result<PreparedBatchOperation> {
        let prepared = |service_request, array_classification| PreparedBatchOperation {
            operation: operation.clone(),
            service_request,
            array_classification,
            packed_bool_write: None,
            plain_write_path: None,
        };
        match operation {
            BatchOperation::Read { tag_name } => {
                if let Some((base_name, index)) = self.parse_array_element_access(tag_name) {
                    let generation = self.schema_generation();
                    let is_packed_bool = self.detect_bool_array_path(&base_name).await?;
                    let classification = PreparedArrayClassification {
                        array_path: base_name.clone(),
                        is_packed_bool,
                        generation,
                    };
                    let request = if is_packed_bool {
                        self.build_read_array_request(&base_name, index / 32, 1)
                    } else {
                        self.build_read_request(tag_name)?
                    };
                    return Ok(prepared(request, Some(classification)));
                }

                Ok(prepared(self.build_read_request(tag_name)?, None))
            }
            BatchOperation::Write { tag_name, value } => {
                let plain_write = |this: &Self,
                                   plan: &mut BatchWritePlan,
                                   classification: Option<PreparedArrayClassification>|
                 -> crate::error::Result<PreparedBatchOperation> {
                    let path = tag_name.to_ascii_lowercase();
                    plan.plain_writes.push(path.clone());
                    let mut operation =
                        prepared(this.build_write_request(tag_name, value)?, classification);
                    operation.plain_write_path = Some(path);
                    Ok(operation)
                };
                if let PlcValue::Bool(bit_value) = value
                    && let Some((base_name, index)) = self.parse_array_element_access(tag_name)
                {
                    let generation = self.schema_generation();
                    let is_packed_bool = self.detect_bool_array_path(&base_name).await?;
                    let mut classification = PreparedArrayClassification {
                        array_path: base_name.clone(),
                        is_packed_bool,
                        generation,
                    };
                    if !is_packed_bool {
                        return plain_write(self, plan, Some(classification));
                    }
                    let dword_index = index / 32;
                    let bit_index = index % 32;
                    let key = (base_name.to_ascii_lowercase(), dword_index);
                    // A write that depends on an earlier one of the batch gets
                    // its DWORD when it is sent; the request built here only
                    // sizes the packet.
                    let dependent = plan.touches(&key);
                    let dword = if dependent {
                        0
                    } else {
                        match self.read_packed_bool_dword(&base_name, dword_index).await {
                            Ok(dword) => dword,
                            Err(error) if Self::is_schema_drift_read_error(&error) => {
                                self.evict_array_type_cache_entry(&base_name);
                                self.diagnostic_counters
                                    .schema_type_contradictions
                                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                                let generation = self.schema_generation();
                                let is_packed_bool =
                                    self.detect_bool_array_path(&base_name).await?;
                                classification = PreparedArrayClassification {
                                    array_path: base_name.clone(),
                                    is_packed_bool,
                                    generation,
                                };
                                if !is_packed_bool {
                                    return plain_write(self, plan, Some(classification));
                                }
                                self.read_packed_bool_dword(&base_name, dword_index).await?
                            }
                            Err(error) => return Err(error),
                        }
                    };
                    let dword = with_bit(dword, bit_index, *bit_value);
                    plan.bool_dwords.insert(key.clone());

                    let request = self.build_write_array_request_with_index(
                        &base_name,
                        dword_index,
                        1,
                        values::BOOL_ARRAY_DWORD,
                        &dword.to_le_bytes(),
                    )?;
                    let mut operation = prepared(request, Some(classification));
                    operation.packed_bool_write = Some(PackedBoolWrite {
                        base_name,
                        key,
                        bit_index,
                        bit_value: *bit_value,
                        dword,
                        dependent,
                    });
                    return Ok(operation);
                }

                plain_write(self, plan, None)
            }
        }
    }

    /// Reads one DWORD of a packed BOOL array from the controller.
    async fn read_packed_bool_dword(
        &mut self,
        base_name: &str,
        dword_index: u32,
    ) -> crate::error::Result<u32> {
        let response = self
            .send_cip_request(&self.build_read_array_request(base_name, dword_index, 1))
            .await?;
        let cip_data = self.extract_cip_from_response(&response)?;
        self.parse_bool_array_dword_response(&cip_data)
    }

    /// Gives each dependent packed BOOL write of `group` its DWORD: the bit
    /// applied to the value the controller confirmed earlier in the batch, or
    /// to a fresh controller read when there is none. Returns, for each
    /// operation, the error that keeps it from being sent.
    ///
    /// The fresh read has no schema-drift recovery: if the array stopped being
    /// a packed BOOL array during the batch, the write fails with the read
    /// error instead of being rebuilt as an ordinary element write. It is
    /// never sent with a DWORD the controller did not confirm.
    async fn finalize_dependent_bool_writes(
        &mut self,
        group: &mut [PreparedBatchOperation],
        confirmed: &PendingBoolDwords,
    ) -> Vec<Option<crate::error::EtherNetIpError>> {
        let mut errors = Vec::with_capacity(group.len());
        for operation in group.iter_mut() {
            let Some(write) = operation
                .packed_bool_write
                .as_mut()
                .filter(|write| write.dependent)
            else {
                errors.push(None);
                continue;
            };
            let base = match confirmed.get(&write.key) {
                Some(dword) => Ok(*dword),
                None => {
                    self.read_packed_bool_dword(&write.base_name, write.key.1)
                        .await
                }
            };
            let request = base.and_then(|base| {
                write.dword = with_bit(base, write.bit_index, write.bit_value);
                self.build_write_array_request_with_index(
                    &write.base_name,
                    write.key.1,
                    1,
                    values::BOOL_ARRAY_DWORD,
                    &write.dword.to_le_bytes(),
                )
            });
            match request {
                Ok(request) => {
                    operation.service_request = request;
                    errors.push(None);
                }
                Err(error) => errors.push(Some(error)),
            }
        }
        errors
    }

    /// Records what the controller's replies to `group` mean for later packed
    /// BOOL writes: an accepted bit write confirms its DWORD, a rejected one
    /// forgets it, and any other write forgets the DWORDs it may change.
    fn record_bool_write_outcomes(
        confirmed: &mut PendingBoolDwords,
        group: &[PreparedBatchOperation],
        accepted: impl Fn(usize) -> bool,
    ) {
        for (index, operation) in group.iter().enumerate() {
            if let Some(write) = &operation.packed_bool_write {
                if accepted(index) {
                    confirmed.insert(write.key.clone(), write.dword);
                } else {
                    confirmed.remove(&write.key);
                }
            }
            if let Some(path) = &operation.plain_write_path {
                forget_overlapping_dwords(confirmed, path);
            }
        }
    }

    /// Parses a Multiple Service Packet response
    fn parse_multiple_service_response(
        &self,
        response: &[u8],
        operations: &[PreparedBatchOperation],
    ) -> crate::error::Result<Vec<std::result::Result<Option<PlcValue>, BatchError>>> {
        if response.len() < 6 {
            return Err(crate::error::EtherNetIpError::Protocol(
                "Response too short for Multiple Service Packet".to_string(),
            ));
        }

        let mut results = Vec::new();

        tracing::trace!(
            "Raw Multiple Service Response ({} bytes): {:02X?}",
            response.len(),
            response
        );

        // First, extract the CIP data from the EtherNet/IP response
        let cip_data = match self.extract_cip_from_response(response) {
            Ok(data) => data,
            Err(e) => {
                tracing::error!("Failed to extract CIP data: {}", e);
                return Err(e);
            }
        };

        tracing::trace!(
            "Extracted CIP data ({} bytes): {:02X?}",
            cip_data.len(),
            cip_data
        );

        if cip_data.len() < 6 {
            return Err(crate::error::EtherNetIpError::Protocol(
                "CIP data too short for Multiple Service Response".to_string(),
            ));
        }

        // Parse Multiple Service Response header from CIP data:
        // [0] = Service Code (0x8A)
        // [1] = Reserved (0x00)
        // [2] = General Status (0x00 for success)
        // [3] = Additional Status Size (0x00)
        // [4-5] = Number of replies (little endian)

        let service_code = cip_data[0];
        let general_status = cip_data[2];
        let num_replies = u16::from_le_bytes([cip_data[4], cip_data[5]]) as usize;

        tracing::debug!(
            "Multiple Service Response: service=0x{:02X}, status=0x{:02X}, replies={}",
            service_code,
            general_status,
            num_replies
        );

        // 0x1E (embedded service error) means at least one embedded service
        // failed; Logix still returns every embedded reply. With
        // continue_on_error, each operation gets its own result below. Without
        // it, the packet fails as a whole, as it always has, which stops the
        // batch. Any other non-zero general status fails the packet.
        let per_operation_results = general_status == CIP_STATUS_EMBEDDED_SERVICE_ERROR
            && self.batch_config.continue_on_error;
        if general_status != 0x00 && !per_operation_results {
            return Err(crate::error::EtherNetIpError::Protocol(
                self.describe_multiple_service_error(
                    general_status,
                    &operations
                        .iter()
                        .map(|prepared| prepared.operation.clone())
                        .collect::<Vec<_>>(),
                ),
            ));
        }

        if num_replies != operations.len() {
            return Err(crate::error::EtherNetIpError::Protocol(format!(
                "Reply count mismatch: expected {}, got {}",
                operations.len(),
                num_replies
            )));
        }

        // Read reply offsets (each is 2 bytes, little endian)
        let mut reply_offsets = Vec::new();
        let mut offset = 6; // Skip header

        for _i in 0..num_replies {
            if offset + 2 > cip_data.len() {
                return Err(crate::error::EtherNetIpError::Protocol(
                    "CIP data too short for reply offsets".to_string(),
                ));
            }
            let reply_offset =
                u16::from_le_bytes([cip_data[offset], cip_data[offset + 1]]) as usize;
            reply_offsets.push(reply_offset);
            offset += 2;
        }

        tracing::trace!("Reply offsets: {:?}", reply_offsets);

        // The reply data starts after all the offsets
        let reply_base_offset = 6 + (num_replies * 2);

        tracing::trace!("Reply base offset: {}", reply_base_offset);

        // Parse each reply
        for (i, &reply_offset) in reply_offsets.iter().enumerate() {
            // Reply offset is relative to position 4 (after service code, reserved, status, additional status size)
            let reply_start = 4 + reply_offset;

            if reply_start >= cip_data.len() {
                results.push(Err(BatchError::Other(
                    "Reply offset beyond CIP data".to_string(),
                )));
                continue;
            }

            // Calculate reply end position
            let reply_end = if i + 1 < reply_offsets.len() {
                // Not the last reply - use next reply's offset as boundary
                4 + reply_offsets[i + 1]
            } else {
                // Last reply - goes to end of CIP data
                cip_data.len()
            };

            if reply_end > cip_data.len() || reply_start >= reply_end {
                results.push(Err(BatchError::Other(
                    "Invalid reply boundaries".to_string(),
                )));
                continue;
            }

            let reply_data = &cip_data[reply_start..reply_end];

            tracing::trace!(
                "Reply {} at offset {}: start={}, end={}, len={}",
                i,
                reply_offset,
                reply_start,
                reply_end,
                reply_data.len()
            );
            tracing::trace!("Reply {} data: {:02X?}", i, reply_data);

            let result = self.parse_individual_reply(reply_data, &operations[i]);
            results.push(result);
        }

        Ok(results)
    }

    /// Parses an individual service reply within a Multiple Service Packet response
    fn parse_individual_reply(
        &self,
        reply_data: &[u8],
        prepared: &PreparedBatchOperation,
    ) -> std::result::Result<Option<PlcValue>, BatchError> {
        if reply_data.len() < 4 {
            return Err(BatchError::SerializationError(
                "Reply too short".to_string(),
            ));
        }

        tracing::trace!(
            "Parsing individual reply ({} bytes): {:02X?}",
            reply_data.len(),
            reply_data
        );

        // Each individual reply in Multiple Service Response has the same format as standalone CIP response:
        // [0] = Service Code (0xCC for read response, 0xCD for write response)
        // [1] = Reserved (0x00)
        // [2] = General Status (0x00 for success)
        // [3] = Additional Status Size (0x00)
        // [4..] = Response data (for reads) or empty (for writes)

        let service_code = reply_data[0];
        let general_status = reply_data[2];

        tracing::trace!(
            "Service code: 0x{:02X}, Status: 0x{:02X}",
            service_code,
            general_status
        );

        if general_status != 0x00 {
            let error_msg = self.get_cip_error_message(general_status);
            return Err(BatchError::CipError {
                status: general_status,
                message: error_msg,
            });
        }

        match &prepared.operation {
            BatchOperation::Write { .. } => {
                // Write operations return no data on success
                Ok(None)
            }
            BatchOperation::Read { .. } => {
                // Read operations return data starting at offset 4
                if reply_data.len() < 6 {
                    return Err(BatchError::SerializationError(
                        "Read reply too short for data".to_string(),
                    ));
                }

                // Parse the data directly (skip the 4-byte header)
                // Data format: [type_low, type_high, value_bytes...]
                let data = &reply_data[4..];
                tracing::trace!("Parsing data ({} bytes): {:02X?}", data.len(), data);

                if data.len() < 2 {
                    return Err(BatchError::SerializationError(
                        "Data too short for type".to_string(),
                    ));
                }

                let data_type = u16::from_le_bytes([data[0], data[1]]);
                let value_data = &data[2..];

                if let Some(classification) = &prepared.array_classification {
                    let returned_is_packed_bool = data_type == values::BOOL_ARRAY_DWORD;
                    if classification.generation != self.schema_generation()
                        || returned_is_packed_bool != classification.is_packed_bool
                    {
                        return Err(BatchError::DataTypeMismatch {
                            expected: if classification.is_packed_bool {
                                "packed BOOL array DWORD".to_string()
                            } else {
                                "ordinary array element".to_string()
                            },
                            actual: format!("CIP type 0x{data_type:04X}"),
                        });
                    }
                }

                tracing::trace!(
                    "Data type: 0x{:04X}, Value data ({} bytes): {:02X?}",
                    data_type,
                    value_data.len(),
                    value_data
                );

                if data_type == values::BOOL_ARRAY_DWORD {
                    if value_data.len() < 4 {
                        return Err(BatchError::SerializationError(
                            "Missing packed BOOL array DWORD value".to_string(),
                        ));
                    }

                    let packed_value = u32::from_le_bytes([
                        value_data[0],
                        value_data[1],
                        value_data[2],
                        value_data[3],
                    ]);

                    if let BatchOperation::Read { tag_name } = &prepared.operation
                        && let Some((_base_name, index)) = self.parse_array_element_access(tag_name)
                    {
                        let bit_index = index % 32;
                        let value = (packed_value >> bit_index) & 1 != 0;
                        tracing::trace!(
                            "Parsed packed BOOL array element '{}' from DWORD 0x{:08X} using bit {} -> {}",
                            tag_name,
                            packed_value,
                            bit_index,
                            value
                        );
                        return Ok(Some(PlcValue::Bool(value)));
                    }
                }

                values::decode_payload(data_type, value_data)
                    .map(Some)
                    .map_err(|e| BatchError::SerializationError(e.to_string()))
            }
        }
    }

    fn prepared_read_needs_schema_recovery(
        &self,
        prepared: &PreparedBatchOperation,
        result: &std::result::Result<Option<PlcValue>, BatchError>,
    ) -> bool {
        if !matches!(prepared.operation, BatchOperation::Read { .. }) {
            return false;
        }
        let Some(classification) = &prepared.array_classification else {
            return false;
        };
        if classification.generation != self.schema_generation() {
            return true;
        }
        match result {
            Err(BatchError::DataTypeMismatch { .. }) => true,
            Err(BatchError::CipError { status, .. }) => {
                matches!(*status, 0x04 | 0x05 | 0x16 | 0xFF)
            }
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        BatchWritePlan, EipClient, PackedBoolWrite, PendingBoolDwords, PreparedArrayClassification,
        PreparedBatchOperation, forget_overlapping_dwords,
    };

    #[test]
    fn pending_dwords_are_forgotten_only_by_overlapping_writes() {
        let pending = || -> PendingBoolDwords {
            [
                (("Bits".to_string(), 0), 1),
                (("Udt.Flags".to_string(), 1), 2),
            ]
            .into_iter()
            .map(|((path, dword), value): ((String, u32), u32)| {
                ((path.to_ascii_lowercase(), dword), value)
            })
            .collect()
        };
        for (tag_name, kept) in [
            ("Other", 2),
            ("Bits2", 2),
            ("Udt.FlagsX", 2),
            ("Bits", 1),
            ("Bits[3]", 1),
            ("Udt", 1),
            ("Udt.Flags[40]", 1),
            ("BITS[3]", 1),
            ("udt", 1),
        ] {
            let mut dwords = pending();
            forget_overlapping_dwords(&mut dwords, tag_name);
            assert_eq!(dwords.len(), kept, "write to {tag_name}");
        }
    }
    use crate::batch::{BatchConfig, BatchError, BatchOperation};
    use crate::types::PlcValue;

    fn bool_write(
        array: &str,
        dword_index: u32,
        bit_index: u32,
        dependent: bool,
    ) -> PreparedBatchOperation {
        let tag_name = format!("{array}[{}]", dword_index * 32 + bit_index);
        PreparedBatchOperation {
            operation: BatchOperation::Write {
                tag_name,
                value: PlcValue::Bool(true),
            },
            service_request: vec![0x4D; 16],
            array_classification: None,
            packed_bool_write: Some(PackedBoolWrite {
                base_name: array.to_string(),
                key: (array.to_ascii_lowercase(), dword_index),
                bit_index,
                bit_value: true,
                dword: 1 << bit_index,
                dependent,
            }),
            plain_write_path: None,
        }
    }

    fn plain_write(tag_name: &str) -> PreparedBatchOperation {
        PreparedBatchOperation {
            operation: BatchOperation::Write {
                tag_name: tag_name.to_string(),
                value: PlcValue::Dint(0),
            },
            service_request: vec![0x4D; 16],
            array_classification: None,
            packed_bool_write: None,
            plain_write_path: Some(tag_name.to_ascii_lowercase()),
        }
    }

    #[test]
    fn write_plan_marks_writes_that_follow_a_touching_write() {
        let mut plan = BatchWritePlan::default();
        let key = |array: &str, dword| (array.to_ascii_lowercase(), dword);
        assert!(!plan.touches(&key("Bits", 0)));
        plan.bool_dwords.insert(key("Bits", 0));
        assert!(plan.touches(&key("BITS", 0)));
        assert!(!plan.touches(&key("Bits", 1)), "another DWORD");
        assert!(!plan.touches(&key("Bits2", 0)), "another array");
        plan.plain_writes.push("udt".to_string());
        assert!(
            plan.touches(&key("Udt.Flags", 3)),
            "the containing structure"
        );
        plan.plain_writes.push("other[2]".to_string());
        assert!(plan.touches(&key("Other", 0)), "an element of the array");
        assert!(!plan.touches(&key("Other2", 0)));
    }

    #[test]
    fn dependent_bool_writes_never_share_a_packet_with_what_they_depend_on() {
        let client = EipClient::new_unconnected_for_testing();
        let groups = client.pack_prepared_operations(vec![
            bool_write("Bits", 0, 1, false),
            bool_write("Bits", 1, 0, false),
            bool_write("Bits", 0, 2, true),
            prepared_read("Other", 8),
            bool_write("Bits", 0, 3, true),
        ]);
        let sizes: Vec<usize> = groups.iter().map(Vec::len).collect();
        // Another DWORD shares the packet; each dependent write starts a new
        // packet after the write to the same DWORD.
        assert_eq!(sizes, [2, 2, 1]);

        let groups = client.pack_prepared_operations(vec![
            plain_write("Udt"),
            bool_write("Udt.Flags", 0, 1, true),
            bool_write("Bits", 0, 1, false),
        ]);
        let sizes: Vec<usize> = groups.iter().map(Vec::len).collect();
        assert_eq!(sizes, [1, 2], "a write to the containing structure");
    }

    #[test]
    fn bool_write_outcomes_confirm_only_accepted_dwords() {
        let key = |array: &str, dword| (array.to_ascii_lowercase(), dword);
        let group = [
            bool_write("Bits", 0, 1, false),
            bool_write("Bits", 1, 2, false),
        ];

        let mut confirmed = PendingBoolDwords::new();
        EipClient::record_bool_write_outcomes(&mut confirmed, &group, |i| i == 0);
        assert_eq!(confirmed.get(&key("Bits", 0)), Some(&0b10));
        assert_eq!(confirmed.get(&key("Bits", 1)), None, "rejected");

        // A rejected write forgets a DWORD confirmed earlier.
        EipClient::record_bool_write_outcomes(&mut confirmed, &group[..1], |_| false);
        assert!(confirmed.is_empty());

        // A failed packet confirms nothing.
        let mut confirmed: PendingBoolDwords = [(key("Bits", 0), 7), (key("Bits", 1), 9)].into();
        EipClient::record_bool_write_outcomes(&mut confirmed, &group, |_| false);
        assert!(confirmed.is_empty());

        // Any write that may change the array forgets its DWORDs, accepted or not.
        let mut confirmed: PendingBoolDwords =
            [(key("Udt.Flags", 0), 7), (key("Bits", 0), 9)].into();
        EipClient::record_bool_write_outcomes(&mut confirmed, &[plain_write("UDT")], |_| true);
        assert_eq!(confirmed.len(), 1);
        assert!(confirmed.contains_key(&key("Bits", 0)));
    }

    fn prepared_read(name: &str, service_len: usize) -> PreparedBatchOperation {
        PreparedBatchOperation {
            operation: BatchOperation::Read {
                tag_name: name.to_string(),
            },
            service_request: vec![0x4C; service_len],
            array_classification: None,
            packed_bool_write: None,
            plain_write_path: None,
        }
    }

    fn classified_read(
        client: &EipClient,
        tag_name: &str,
        is_packed_bool: bool,
    ) -> PreparedBatchOperation {
        let array_path = client
            .parse_array_element_access(tag_name)
            .expect("test tag should be an array element")
            .0;
        PreparedBatchOperation {
            operation: BatchOperation::Read {
                tag_name: tag_name.to_string(),
            },
            service_request: Vec::new(),
            array_classification: Some(PreparedArrayClassification {
                array_path,
                is_packed_bool,
                generation: client.schema_generation(),
            }),
            packed_bool_write: None,
            plain_write_path: None,
        }
    }

    #[test]
    fn batch_packing_respects_packet_size_and_operation_count() {
        let mut client = EipClient::new_unconnected_for_testing();
        client.configure_batch_operations(BatchConfig {
            max_operations_per_packet: 4,
            max_packet_size: 80,
            ..BatchConfig::default()
        });

        let operations: Vec<_> = (0..10)
            .map(|index| prepared_read(&format!("Tag{index}"), 20))
            .collect();
        let groups = client.pack_prepared_operations(operations);

        assert!(
            groups.len() > 1,
            "expected packet-size budget to split the batch"
        );
        for group in &groups {
            assert!(
                group.len() <= 4,
                "group exceeds max_operations_per_packet: {}",
                group.len()
            );
            assert!(
                client.group_wire_len(group) <= 80,
                "group exceeds max_packet_size: {}",
                client.group_wire_len(group)
            );
        }
    }

    #[test]
    fn batch_packing_keeps_single_oversized_operation() {
        let mut client = EipClient::new_unconnected_for_testing();
        client.configure_batch_operations(BatchConfig {
            max_operations_per_packet: 20,
            max_packet_size: 32,
            ..BatchConfig::default()
        });

        let groups = client.pack_prepared_operations(vec![
            prepared_read("TooLarge", 64),
            prepared_read("Small1", 4),
            prepared_read("Small2", 4),
        ]);

        assert_eq!(groups.len(), 2);
        assert_eq!(groups[0].len(), 1);
        assert!(
            client.group_wire_len(&groups[0]) > 32,
            "single oversized operation should be sent alone, not dropped"
        );
        assert!(
            client.group_wire_len(&groups[1]) <= 32,
            "small trailing operations should share a packet"
        );
    }

    #[test]
    fn batch_reply_detects_both_packed_bool_transition_directions() {
        let client = EipClient::new_unconnected_for_testing();
        let ordinary = classified_read(&client, "ControllerArray[40]", false);
        let packed = classified_read(&client, "Program:Main.BoolArray[63]", true);

        let packed_reply = [0xCC, 0, 0, 0, 0xD3, 0, 0, 0, 0, 0];
        let ordinary_reply = [0xCC, 0, 0, 0, 0xC4, 0, 42, 0, 0, 0];

        assert!(matches!(
            client.parse_individual_reply(&packed_reply, &ordinary),
            Err(BatchError::DataTypeMismatch { .. })
        ));
        assert!(matches!(
            client.parse_individual_reply(&ordinary_reply, &packed),
            Err(BatchError::DataTypeMismatch { .. })
        ));
    }

    #[test]
    fn ordinary_array_type_change_dint_to_real_stays_addressing_compatible() {
        let client = EipClient::new_unconnected_for_testing();
        let ordinary = classified_read(&client, "Program:Main.Values[5]", false);
        let real_reply = [0xCC, 0, 0, 0, 0xCA, 0, 0, 0, 0x80, 0x3F];

        assert!(matches!(
            client.parse_individual_reply(&real_reply, &ordinary),
            Ok(Some(PlcValue::Real(value))) if value == 1.0
        ));
    }

    #[tokio::test]
    async fn generation_change_and_symbol_errors_are_recoverable_for_reads_only() {
        let client = EipClient::new_unconnected_for_testing();
        let read = classified_read(&client, "ControllerArray[33]", true);
        let write = PreparedBatchOperation {
            operation: BatchOperation::Write {
                tag_name: "ControllerArray[33]".to_string(),
                value: PlcValue::Bool(true),
            },
            service_request: Vec::new(),
            array_classification: read.array_classification.clone(),
            packed_bool_write: None,
            plain_write_path: None,
        };

        client.refresh_schema().await;

        assert!(client.prepared_read_needs_schema_recovery(&read, &Ok(None)));
        assert!(client.prepared_read_needs_schema_recovery(
            &read,
            &Err(BatchError::CipError {
                status: 0x05,
                message: "Path destination unknown".to_string(),
            })
        ));
        assert!(!client.prepared_read_needs_schema_recovery(
            &write,
            &Err(BatchError::CipError {
                status: 0x05,
                message: "Path destination unknown".to_string(),
            })
        ));
    }
}
