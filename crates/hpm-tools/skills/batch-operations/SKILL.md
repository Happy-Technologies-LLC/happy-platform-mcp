---
name: batch-operations
version: 1.1.1
description: Bulk create, update, upsert, and delete with relationships, dry runs, and error handling. Use when creating, changing, deleting, or importing many records at once.
author: Happy Technologies LLC
tags: [admin, batch, bulk, performance, optimization, mass-update, data-migration]
platforms: [claude-code, claude-desktop, chatgpt, cursor, any]
tools:
  mcp:
    - SN-Batch-Create
    - SN-Batch-Update
    - SN-Bulk-Update
    - SN-Bulk-Delete
    - SN-Upsert-Records
    - SN-Aggregate
    - SN-Query-Table
    - SN-Create-Record
    - SN-Update-Record
    - SN-Execute-Background-Script
  rest:
    - /api/now/table/{table_name}
    - /api/now/import/{table_name}
  native:
    - Bash
    - Read
complexity: advanced
estimated_time: 20-60 minutes
---

# Batch Operations

## Overview

This skill covers efficient techniques for bulk operations in ServiceNow:

- Mass record creation with proper relationships
- Bulk updates with validation and error handling
- Performance considerations for large datasets
- Transaction management and rollback strategies
- Parallel processing patterns

**When to use:** When creating or updating many records at once, data migrations, bulk imports, or mass data corrections.

**Who should use this:** Administrators, developers, and data migration specialists.

## Prerequisites

- **Roles:** `admin` or table-specific write permissions
- **Access:** Target tables and related reference tables
- **Knowledge:** GlideRecord API, table relationships, ServiceNow data model
- **Environment:** Test in sub-production first for large operations
- **Server:** Happy Platform MCP 7.3.1 or later for `SN-Aggregate`, `SN-Bulk-Update`, `SN-Bulk-Delete`, and
  `SN-Upsert-Records`. If a tool is not listed, say so; do not replace it with a background script without approval.

## Choosing a Tool

| Task | Tool | Limit per call |
|------|------|----------------|
| Create explicit records | `SN-Batch-Create` | 100 operations |
| Update known sys_ids, different data each | `SN-Batch-Update` | 100 updates |
| Same change to every record matching a query | `SN-Bulk-Update` | 1,000 records |
| Delete every record matching a query | `SN-Bulk-Delete` | 1,000 records |
| Create or update by key fields (deploys, imports) | `SN-Upsert-Records` | 100 records |
| Computed or conditional logic, or more than these limits | `SN-Execute-Background-Script`, scheduled job, or import set | - |

Each tool validates its whole input before the first write. None of them is a database transaction: records are written one at a time.

## Procedure

### Phase 1: Mass Record Creation

#### Step 1.1: Simple Batch Create

Create multiple records in a single operation.

**Using MCP:**
```
Tool: SN-Batch-Create
Parameters:
  operations:
    - table: incident
      data:
        short_description: "Server down - Web01"
        caller_id: <user_sys_id>
        category: hardware
        impact: 1
        urgency: 1
    - table: incident
      data:
        short_description: "Server down - Web02"
        caller_id: <user_sys_id>
        category: hardware
        impact: 1
        urgency: 1
    - table: incident
      data:
        short_description: "Server down - Web03"
        caller_id: <user_sys_id>
        category: hardware
        impact: 1
        urgency: 1
```

**Response:**
```json
{
  "success": true,
  "created_count": 3,
  "sys_ids": {
    "operation_0": "<sys_id>",
    "operation_1": "<sys_id>",
    "operation_2": "<sys_id>"
  },
  "errors": []
}
```

By default (`transaction: true`) the call stops at the first failed operation and deletes the records it already created, in reverse order. The error lists the failed operation, the rolled-back sys_ids, and any it could not delete. With `transaction: false` every operation is tried and nothing is deleted.
Before 7.3.1 nothing is deleted: records created before the failure remain, and the error lists them.

#### Step 1.2: Parallel MCP Calls

For maximum throughput, use parallel MCP calls in a single message.

**Parallel Incident Creation (10 records):**
```
# Call 1:
Tool: SN-Create-Record
Parameters:
  table_name: incident
  data:
    short_description: "Batch test 1"
    category: inquiry

# Call 2:
Tool: SN-Create-Record
Parameters:
  table_name: incident
  data:
    short_description: "Batch test 2"
    category: inquiry

# Call 3-10: Continue pattern...
```

Whether calls actually run at the same time depends on the MCP client.

#### Step 1.3: Create with Relationships

Name a record with `save_as` and reference it in later operations as `${name}`. One call creates the parent and its children.

**Using MCP:**
```
Tool: SN-Batch-Create
Parameters:
  operations:
    - table: change_request
      save_as: chg
      data:
        short_description: "Server Infrastructure Upgrade"
        category: hardware
        type: normal
    - table: change_task
      data:
        change_request: ${chg}
        short_description: "Backup existing configuration"
        change_task_type: planning
        order: 100
    - table: change_task
      data:
        change_request: ${chg}
        short_description: "Install new hardware"
        change_task_type: implementation
        order: 200
    - table: change_task
      data:
        change_request: ${chg}
        short_description: "Verify functionality"
        change_task_type: testing
        order: 300
```

#### Step 1.4: Background Script for Complex Creation

Use `SN-Execute-Background-Script` only when the records must be computed on the instance (loops over query results, conditional logic) or exceed 100 per call.

### Phase 2: Bulk Updates

#### Step 2.1: Simple Batch Update

Update multiple records by sys_id.

**Using MCP:**
```
Tool: SN-Batch-Update
Parameters:
  updates:
    - table: incident
      sys_id: <incident_1_sys_id>
      data:
        impact: 2
        urgency: 1
        state: 2
        work_notes: "Escalated per management request"
    - table: incident
      sys_id: <incident_2_sys_id>
      data:
        impact: 2
        urgency: 1
        state: 2
        work_notes: "Escalated per management request"
    - table: incident
      sys_id: <incident_3_sys_id>
      data:
        impact: 2
        urgency: 1
        state: 2
        work_notes: "Escalated per management request"
```

A failed update does not stop the others unless `stop_on_error: true`.

#### Step 2.2: Query-Based Bulk Update

`SN-Bulk-Update` sets the same field values on every record matching an encoded query. It takes two calls.

**1. Dry run (the default) - returns the match count and a sample, writes nothing:**
```
Tool: SN-Bulk-Update
Parameters:
  table: incident
  query: active=true^category=inquiry^priority=5
  data:
    urgency: 2
    work_notes: "Urgency adjusted per SLA review"
```

**2. Apply - same arguments plus `dry_run: false` and the reported count:**
```
Tool: SN-Bulk-Update
Parameters:
  table: incident
  query: active=true^category=inquiry^priority=5
  data:
    urgency: 2
    work_notes: "Urgency adjusted per SLA review"
  dry_run: false
  expected_count: <count_from_dry_run>
```

- The server recounts and refuses, writing nothing, if the count differs from `expected_count`.
- At most 1,000 records per call; narrow the query if more match.
- ServiceNow ignores unknown field names in an encoded query, so a typo can match the whole table. Check the dry run's count and sample before applying.
- There is no rollback. `stop_on_error` (default false) and cancellation leave earlier records changed.

#### Step 2.3: Conditional Updates

Apply different updates to different record sets with one query per rule. Dry run each first, as above.

```
Tool: SN-Bulk-Update
Parameters:
  table: incident
  query: active=true^priority=1^assigned_toISEMPTY
  data:
    assignment_group: <critical_response_group_sys_id>
    work_notes: "Auto-assigned to Critical Response Team"
```

```
Tool: SN-Bulk-Update
Parameters:
  table: incident
  query: active=true^priority=2^state=1^sys_created_on<javascript:gs.daysAgo(2)
  data:
    escalation: 1
    work_notes: "Auto-escalated: P2 older than 2 days without progress"
```

#### Step 2.4: Query-Based Bulk Delete

`SN-Bulk-Delete` permanently deletes every record matching an encoded query, with the same dry run, `expected_count`, and 1,000-record rules as `SN-Bulk-Update`.

```
Tool: SN-Bulk-Delete
Parameters:
  table: sys_user_group
  query: nameSTARTSWITHtest_batch_
```

Review the sample, then repeat with `dry_run: false` and `expected_count`. Deleted records are not restored by any rollback in this server.

#### Step 2.5: Upsert by Key Fields

`SN-Upsert-Records` makes records exist with given values: each is matched on all `key_fields`; no match creates it, one match updates only the fields that differ, several matches refuse the call. Use it for deploys and repeatable imports.

```
Tool: SN-Upsert-Records
Parameters:
  table_name: sys_properties
  key_fields: [name]
  records:
    - name: x_myapp.feature.enabled
      value: "true"
      type: boolean
    - name: x_myapp.retry.limit
      value: "3"
      type: integer
  dry_run: true
```

- `dry_run` defaults to **false** here: set it to `true` to see `would_create`, `would_update`, `unchanged`, and `refused` without writing.
- Reference fields take sys_ids, not display values.
- One refused record refuses the whole call. Updating a record owned by another application scope is refused unless `allow_cross_scope: true`.
- The result reports whether each write was captured in the current update set.

### Phase 3: Performance Optimization

#### Step 3.1: Batch Processing Pattern

Process large datasets in manageable batches.

```
Tool: SN-Execute-Background-Script
Parameters:
  script: |
    // Optimized batch processing
    var CONFIG = {
      table: 'incident',
      query: 'active=true',
      batchSize: 200,
      maxBatches: 50,
      pauseBetweenBatches: false  // true adds 100ms delay
    };

    var totalProcessed = 0;
    var batchNum = 0;
    var startTime = new GlideDateTime();

    while (batchNum < CONFIG.maxBatches) {
      var gr = new GlideRecord(CONFIG.table);
      gr.addEncodedQuery(CONFIG.query);
      gr.orderBy('sys_created_on');
      gr.chooseWindow(batchNum * CONFIG.batchSize, (batchNum + 1) * CONFIG.batchSize);
      gr.query();

      if (!gr.hasNext()) {
        break;
      }

      var batchProcessed = 0;
      while (gr.next()) {
        // Process record (minimal operations for speed)
        batchProcessed++;
      }

      totalProcessed += batchProcessed;
      batchNum++;

      // Progress logging every 10 batches
      if (batchNum % 10 === 0) {
        gs.info('Progress: Batch ' + batchNum + ', Total processed: ' + totalProcessed);
      }

      // Optional pause to reduce system load
      if (CONFIG.pauseBetweenBatches) {
        gs.sleep(100);
      }
    }

    var endTime = new GlideDateTime();
    var duration = GlideDateTime.subtract(startTime, endTime).getNumericValue() / 1000;
    var rate = totalProcessed / duration;

    gs.info('Complete: ' + totalProcessed + ' records in ' + duration.toFixed(2) + ' seconds (' + rate.toFixed(0) + ' records/sec)');
  description: Optimized batch processing with metrics
```

#### Step 3.2: Optimize Queries

Use efficient query patterns for bulk operations.

**Use SN-Aggregate for Counts:**
```
Tool: SN-Aggregate
Parameters:
  table_name: incident
  query: active=true
  group_by: priority
  display_value: true
```

**Use setWorkflow(false) for Bulk Updates:**

The bulk tools run business rules on every write. Skipping them needs a background script.

```
Tool: SN-Execute-Background-Script
Parameters:
  script: |
    // Backfill a field without running business rules
    var gr = new GlideRecord('incident');
    gr.addQuery('state', 7);  // Closed
    gr.addQuery('contact_type', '');
    gr.addQuery('sys_updated_on', '<', gs.daysAgo(365));
    gr.setLimit(1000);
    gr.query();

    var DRY_RUN = true;  // Set to false only after the count is reviewed and approved
    var count = 0;
    while (gr.next()) {
      count++;
      if (DRY_RUN) continue;
      gr.contact_type = '<approved_value>';
      gr.setWorkflow(false);  // Disable business rules for this write
      gr.update();
    }

    gs.info((DRY_RUN ? '[DRY RUN] Would update ' : 'Updated ') + count + ' incidents');
  description: Bulk backfill with business rules disabled
```

**Warning:** Only disable workflows when you fully understand the implications.

#### Step 3.3: Memory Optimization

Prevent memory issues with large datasets.

```
Tool: SN-Execute-Background-Script
Parameters:
  script: |
    // Memory-efficient processing
    var BATCH_SIZE = 100;
    var offset = 0;
    var totalProcessed = 0;
    var hasMore = true;

    while (hasMore) {
      // Use GlideRecord with window to avoid loading all records
      var gr = new GlideRecord('cmdb_ci');
      gr.addQuery('operational_status', 1);
      gr.orderBy('sys_id');  // Consistent ordering
      gr.chooseWindow(offset, offset + BATCH_SIZE);
      gr.query();

      if (gr.getRowCount() === 0) {
        hasMore = false;
        break;
      }

      while (gr.next()) {
        // Process record - avoid storing in arrays
        // Direct operations only
        totalProcessed++;
      }

      offset += BATCH_SIZE;

      // Check if we got fewer than batch size (last batch)
      if (gr.getRowCount() < BATCH_SIZE) {
        hasMore = false;
      }
    }

    gs.info('Processed ' + totalProcessed + ' CI records');
  description: Memory-efficient CI processing
```

### Phase 4: Error Handling

#### Step 4.1: Individual Record Error Handling

Track successes and failures separately.

```
Tool: SN-Execute-Background-Script
Parameters:
  script: |
    // Comprehensive error tracking
    var DRY_RUN = true;  // Set to false only after the result list is reviewed and approved
    var results = {
      success: [],
      errors: [],
      skipped: []
    };

    var gr = new GlideRecord('incident');
    gr.addQuery('active', true);
    gr.setLimit(100);
    gr.query();

    while (gr.next()) {
      try {
        // Validation
        if (gr.short_description.nil()) {
          results.skipped.push({
            number: gr.number.toString(),
            reason: 'Missing short description'
          });
          continue;
        }

        // Attempt update
        if (!DRY_RUN) {
          gr.work_notes = 'Batch processed on ' + new GlideDateTime().getDisplayValue();
          gr.update();
        }

        results.success.push({
          number: gr.number.toString(),
          sys_id: gr.sys_id.toString()
        });

      } catch (e) {
        results.errors.push({
          number: gr.number.toString(),
          error: e.message
        });
      }
    }

    gs.info((DRY_RUN ? '[DRY RUN] ' : '') + 'Results Summary:');
    gs.info('  Success: ' + results.success.length);
    gs.info('  Errors: ' + results.errors.length);
    gs.info('  Skipped: ' + results.skipped.length);

    if (results.errors.length > 0) {
      gs.error('Errors:\n' + JSON.stringify(results.errors, null, 2));
    }

    if (results.skipped.length > 0) {
      gs.warn('Skipped:\n' + JSON.stringify(results.skipped, null, 2));
    }
  description: Batch update with comprehensive error tracking
```

#### Step 4.2: Retry Pattern

Implement retry logic for transient failures.

```
Tool: SN-Execute-Background-Script
Parameters:
  script: |
    // Retry pattern for batch operations
    var MAX_RETRIES = 3;
    var RETRY_DELAY = 1000;  // milliseconds

    function updateWithRetry(tableName, sysId, data) {
      var attempts = 0;
      var lastError = null;

      while (attempts < MAX_RETRIES) {
        attempts++;
        try {
          var gr = new GlideRecord(tableName);
          if (gr.get(sysId)) {
            for (var field in data) {
              gr[field] = data[field];
            }
            gr.update();
            return { success: true, attempts: attempts };
          } else {
            return { success: false, error: 'Record not found', attempts: attempts };
          }
        } catch (e) {
          lastError = e.message;
          gs.warn('Attempt ' + attempts + ' failed: ' + e.message);
          if (attempts < MAX_RETRIES) {
            gs.sleep(RETRY_DELAY * attempts);  // Linear backoff
          }
        }
      }

      return { success: false, error: lastError, attempts: attempts };
    }

    // Example usage
    var recordsToUpdate = [
      { sys_id: '[sys_id_1]', data: { state: 2 } },
      { sys_id: '[sys_id_2]', data: { state: 2 } }
    ];

    var results = [];
    recordsToUpdate.forEach(function(record) {
      var result = updateWithRetry('incident', record.sys_id, record.data);
      result.sys_id = record.sys_id;
      results.push(result);
    });

    gs.info('Update Results:\n' + JSON.stringify(results, null, 2));
  description: Batch update with retry logic
```

#### Step 4.3: Rollback

- `SN-Batch-Create` removes what it created when an operation fails (`transaction: true`, the default; server 7.3.1
  or later).
- `SN-Execute-Background-Script` records a rollback context by default (`record_for_rollback`), so the run's record changes can be reverted from the link in its result.
- `SN-Bulk-Update`, `SN-Bulk-Delete`, `SN-Batch-Update`, and `SN-Upsert-Records` have no rollback. Query and save the current values first if you may need to restore them.

### Phase 5: Data Migration Patterns

#### Step 5.1: Table-to-Table Migration

Migrate data between tables with transformation.

```
Tool: SN-Execute-Background-Script
Parameters:
  script: |
    // Table-to-table migration
    var SOURCE_TABLE = 'x_old_app_requests';
    var TARGET_TABLE = 'sc_request';
    var BATCH_SIZE = 100;

    var fieldMapping = {
      'old_number': 'number',
      'old_description': 'description',
      'requestor': 'requested_for',
      'submit_date': 'opened_at'
    };

    var migrated = 0;
    var errors = 0;

    var source = new GlideRecord(SOURCE_TABLE);
    source.addQuery('migrated', false);
    source.setLimit(BATCH_SIZE);
    source.query();

    while (source.next()) {
      try {
        var target = new GlideRecord(TARGET_TABLE);
        target.initialize();

        // Apply field mapping
        for (var oldField in fieldMapping) {
          var newField = fieldMapping[oldField];
          target[newField] = source[oldField];
        }

        // Transform values
        target.state = mapState(source.old_state);
        target.priority = mapPriority(source.old_priority);

        var newSysId = target.insert();

        // Mark source as migrated
        source.migrated = true;
        source.migrated_to = newSysId;
        source.update();

        migrated++;

      } catch (e) {
        errors++;
        gs.error('Error migrating ' + source.old_number + ': ' + e.message);
      }
    }

    gs.info('Migration complete: ' + migrated + ' migrated, ' + errors + ' errors');

    function mapState(oldState) {
      var stateMap = { 'open': 1, 'in_progress': 2, 'closed': 3 };
      return stateMap[oldState] || 1;
    }

    function mapPriority(oldPriority) {
      var priorityMap = { 'critical': 1, 'high': 2, 'medium': 3, 'low': 4 };
      return priorityMap[oldPriority] || 4;
    }
  description: Table-to-table data migration with transformation
```

#### Step 5.2: External Data Import

Import data from an external source with `SN-Upsert-Records`, keyed on a field that identifies each record (here `email`). Look up reference values first, because reference fields take sys_ids.

```
Tool: SN-Query-Table
Parameters:
  table_name: cmn_department
  query: nameINIT,HR,Finance
  fields: sys_id,name
```

```
Tool: SN-Upsert-Records
Parameters:
  table_name: sys_user
  key_fields: [email]
  records:
    - email: user1@company.com
      user_name: user1
      first_name: John
      last_name: Doe
      department: <it_department_sys_id>
    - email: user2@company.com
      user_name: user2
      first_name: Jane
      last_name: Smith
      department: <hr_department_sys_id>
  dry_run: true
```

Review the plan, then call again with `dry_run: false`. Send more than 100 records as several calls, or use an import set.

## Tool Usage Summary

| Operation | MCP Tool | Purpose |
|-----------|----------|---------|
| Batch Create | SN-Batch-Create | Create up to 100 records, with references between them |
| Batch Update | SN-Batch-Update | Update up to 100 records by sys_id |
| Bulk Update | SN-Bulk-Update | Same change to every record matching a query |
| Bulk Delete | SN-Bulk-Delete | Delete every record matching a query |
| Upsert | SN-Upsert-Records | Create or update by key fields |
| Count | SN-Aggregate | Size an operation and verify the result |
| Single record | SN-Create-Record, SN-Update-Record | One-off writes |
| Complex Batch | SN-Execute-Background-Script | Advanced logic |
| Query | SN-Query-Table | Find records for batch operations |

## Best Practices

- **Always Test First:** Use the dry run of the bulk and upsert tools, or run on a small subset
- **Use Limits:** Never process unlimited records
- **Batch Appropriately:** 100-500 records per batch for optimal performance
- **Log Progress:** Report progress every 10-100 operations
- **Handle Errors:** Implement try-catch for each record
- **Track Changes:** Store old values for potential rollback
- **Consider Business Rules:** Use setWorkflow(false) only when appropriate
- **Monitor Performance:** Track processing rate (records/second)
- **Verify Afterwards:** Confirm the result with `SN-Aggregate` or `SN-Query-Table`; no tool here is all-or-nothing
- **Document Operations:** Log what was changed for audit purposes

## Troubleshooting

### Operation Timeouts

**Symptom:** Script execution stops mid-process
**Causes:**
- Too many records in single execution
- Complex business rules triggered
**Solution:**
- Reduce batch size
- Use self-scheduling pattern
- Disable workflows if appropriate

### Memory Errors

**Symptom:** "Out of memory" or slow performance
**Causes:**
- Loading too many records at once
- Storing results in arrays
**Solution:**
- Use chooseWindow() for pagination
- Process and discard immediately
- Avoid accumulating results in memory

### Duplicate Records Created

**Symptom:** Multiple copies of same record
**Causes:**
- Missing unique constraint check
- Script ran multiple times
**Solution:**
- Use `SN-Upsert-Records`, or check for an existing record before inserting
- Use unique keys for deduplication
- Add idempotency checks

### Business Rules Not Firing

**Symptom:** Expected side effects not occurring
**Causes:**
- setWorkflow(false) in use
- Record updated incorrectly
**Solution:**
- Remove setWorkflow(false) if rules are needed
- Verify field updates are valid
- Check business rule conditions

## Related Skills

- `script-execution` - Background script execution
- `update-set-management` - Track batch operation changes
- `user-provisioning` - Bulk user operations
- `deployment-workflow` - Deploy batch scripts between instances

## References

- [ServiceNow GlideRecord](https://developer.servicenow.com/dev.do#!/reference/api/utah/server/c_GlideRecordScopedAPI)
- [GlideAggregate](https://developer.servicenow.com/dev.do#!/reference/api/utah/server/c_GlideAggregateScopedAPI)
- [Import Sets](https://docs.servicenow.com/bundle/utah-platform-administration/page/administer/import-sets/concept/c_ImportSets.html)
- [Performance Best Practices](https://developer.servicenow.com/dev.do#!/guides/utah/now-platform/tpb-guide/scripting_technical_best_practices)
