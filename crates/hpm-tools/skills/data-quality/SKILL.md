---
name: data-quality
version: 1.1.1
description: CMDB data quality management including KPIs, duplicate detection, stale records, and reconciliation. Use when assessing CMDB health or cleaning up incomplete, duplicate, stale, or orphaned CIs.
author: Happy Technologies LLC
tags: [cmdb, data-quality, governance, reconciliation, compliance, itil]
platforms: [claude-code, claude-desktop, chatgpt, cursor, any]
tools:
  mcp:
    - SN-Query-Table
    - SN-Update-Record
    - SN-Aggregate
    - SN-List-CmdbCis
    - SN-Execute-Background-Script
    - SN-Get-Table-Schema
  rest:
    - /api/now/table/cmdb_ci
    - /api/now/table/cmdb_rel_ci
    - /api/now/table/cmdb_ci_service
    - /api/now/stats/cmdb_ci
  native:
    - Bash
complexity: advanced
estimated_time: 45-60 minutes
---

# CMDB Data Quality Management

## Overview

A CMDB is only as valuable as its data quality. Poor data leads to failed changes, incorrect impact analysis, and loss of trust. This skill covers:

- Measuring data quality KPIs (completeness, accuracy, consistency)
- Detecting and resolving duplicate CIs
- Identifying and managing stale/orphan records
- Implementing reconciliation processes
- Establishing ongoing data governance

**When to use:** During CMDB health assessments, before major changes, as part of regular maintenance, or when CMDB trust is low.

**Value proposition:** High-quality CMDB data can reduce change failure rates by 50%, decrease incident resolution time by 30%, and improve audit compliance.

## Prerequisites

- **Roles:** `cmdb_admin` for full access, `itil` for read-only assessment
- **Access:** cmdb_ci, cmdb_rel_ci, sys_audit tables
- **Server:** Happy Platform MCP 7.3.1 or later for `SN-Aggregate`. If the tool is not listed, say so; do not replace
  it with a background script without approval.
- **Knowledge:** CMDB structure, identification rules
- **Related skills:** `ci-discovery`, `relationship-mapping`

## Data Quality Dimensions

| Dimension | Definition | Target | Measurement |
|-----------|------------|--------|-------------|
| **Completeness** | Required fields populated | >95% | % records with all mandatory fields |
| **Accuracy** | Data matches reality | >90% | % verified against authoritative source |
| **Consistency** | No conflicting data | >98% | % records without conflicts |
| **Timeliness** | Data is current | <30 days | % updated within threshold |
| **Uniqueness** | No duplicates | >99% | % unique records |
| **Validity** | Values within allowed ranges | >99% | % passing validation rules |

## Procedure

### Step 1: Assess Completeness

Completeness measures whether required fields are populated.

**Define mandatory fields by CI class:**

| CI Class | Mandatory Fields |
|----------|------------------|
| cmdb_ci_server | name, ip_address, os, operational_status, support_group |
| cmdb_ci_appl | name, version, operational_status, support_group, install_status |
| cmdb_ci_service | name, operational_status, busines_criticality, owned_by |
| cmdb_ci_db_instance | name, version, operational_status |

**Check completeness for servers:**
```
Tool: SN-Query-Table
Parameters:
  table_name: cmdb_ci_server
  query: operational_status=1^nameISEMPTY^ORip_addressISEMPTY^ORsupport_groupISEMPTY
  fields: sys_id,name,ip_address,support_group
  limit: 100
```

**Compute the completeness rate** for a class from two counts:
```
Tool: SN-Aggregate
Parameters:
  table_name: cmdb_ci_server
  query: operational_status=1
```
```
Tool: SN-Aggregate
Parameters:
  table_name: cmdb_ci_server
  query: operational_status=1^nameISEMPTY^ORip_addressISEMPTY^ORosISEMPTY^ORoperational_statusISEMPTY^ORsupport_groupISEMPTY
```
Completeness = 1 - (incomplete / total). Repeat for each class in the table above with its mandatory fields.

### Step 2: Detect Duplicates

Duplicates undermine CMDB trust and cause confusion.

**Find potential duplicates by name:**
```
Tool: SN-Aggregate
Parameters:
  table_name: cmdb_ci
  query: operational_status=1^nameISNOTEMPTY
  group_by: name
  having: count^name^>^1
  order_by: COUNT^DESC
```

**Find duplicates by IP address:**
```
Tool: SN-Aggregate
Parameters:
  table_name: cmdb_ci_computer
  query: operational_status=1^ip_addressISNOTEMPTY
  group_by: ip_address
  having: count^ip_address^>^1
  order_by: COUNT^DESC
```

**Find duplicates by serial number:**
```
Tool: SN-Aggregate
Parameters:
  table_name: cmdb_ci_hardware
  query: operational_status=1^serial_numberISNOTEMPTY
  group_by: serial_number
  having: count^serial_number^>^1
  order_by: COUNT^DESC
```

**Show the records behind a duplicate group:**
```
Tool: SN-Query-Table
Parameters:
  table_name: cmdb_ci
  query: operational_status=1^name=[duplicate_name]
  fields: sys_id,name,sys_class_name,ip_address,sys_created_on,sys_updated_on
```

### Step 3: Identify Stale Records

Stale records haven't been updated within acceptable timeframes.

**Define staleness thresholds:**

| CI Type | Staleness Threshold | Rationale |
|---------|---------------------|-----------|
| Servers | 30 days | Should be scanned regularly |
| Applications | 60 days | Less dynamic than infrastructure |
| Services | 90 days | Business services change slowly |
| Network (`cmdb_ci_netgear`) | 14 days | Network scans are frequent |

**Find stale server records:**
```
Tool: SN-Query-Table
Parameters:
  table_name: cmdb_ci_server
  query: operational_status=1^sys_updated_on<javascript:gs.daysAgo(30)
  fields: name,ip_address,sys_updated_on,discovery_source
  limit: 100
```

**Measure freshness per class** with two counts (change the table and the number of days to match the thresholds above):
```
Tool: SN-Aggregate
Parameters:
  table_name: cmdb_ci_server
  query: operational_status=1
```
```
Tool: SN-Aggregate
Parameters:
  table_name: cmdb_ci_server
  query: operational_status=1^sys_updated_on<javascript:gs.daysAgo(30)
```
Freshness = 1 - (stale / total).

### Step 4: Check Relationship Health

Relationships are a key quality dimension.

**Find orphan CIs (no relationships):**
```
Tool: SN-Execute-Background-Script
Parameters:
  description: Find CIs with no relationships
  script: |
    var ciClasses = ['cmdb_ci_server', 'cmdb_ci_appl', 'cmdb_ci_db_instance'];
    var orphans = {};

    ciClasses.forEach(function(ciClass) {
      orphans[ciClass] = [];

      var gr = new GlideRecord(ciClass);
      gr.addQuery('operational_status', '1');
      gr.query();

      while (gr.next()) {
        var hasRel = new GlideRecord('cmdb_rel_ci');
        hasRel.addQuery('parent', gr.getUniqueValue())
          .addOrCondition('child', gr.getUniqueValue());
        hasRel.setLimit(1);
        hasRel.query();

        if (!hasRel.hasNext()) {
          orphans[ciClass].push({
            sys_id: gr.sys_id.toString(),
            name: gr.name.toString()
          });
        }
      }
    });

    gs.info('=== ORPHAN CI REPORT ===');
    for (var cls in orphans) {
      gs.info(cls + ': ' + orphans[cls].length + ' orphans');
      orphans[cls].slice(0, 5).forEach(function(o) {
        gs.info('  ' + o.name + ' (' + o.sys_id + ')');
      });
    }
```

**Find invalid relationships:**
```
Tool: SN-Query-Table
Parameters:
  table_name: cmdb_rel_ci
  query: parent.operational_status!=1^ORchild.operational_status!=1
  fields: parent.name,child.name,parent.operational_status,child.operational_status
  limit: 50
```

### Step 5: Validate Data Accuracy

Compare CMDB data against authoritative sources.

**Validate against discovery data:**
```
Tool: SN-Execute-Background-Script
Parameters:
  description: Compare CMDB to discovery data
  script: |
    // Find CIs where CMDB data differs from discovery
    var mismatches = [];

    var gr = new GlideRecord('cmdb_ci_server');
    gr.addQuery('operational_status', '1');
    gr.addNotNullQuery('discovery_source');
    gr.query();

    while (gr.next()) {
      var issues = [];

      // Check if last discovery was recent
      if (gr.last_discovered) {
        var lastDisc = new GlideDateTime(gr.last_discovered);
        var now = new GlideDateTime();
        // getNumericValue() is in milliseconds
        var daysSince = (now.getNumericValue() - lastDisc.getNumericValue()) / (24 * 60 * 60 * 1000);

        if (daysSince > 30) {
          issues.push('Not discovered in ' + Math.round(daysSince) + ' days');
        }
      }

      // Check for empty critical fields that discovery should populate
      if (!gr.os || gr.os.toString() === '') {
        issues.push('OS not set');
      }
      if (!gr.cpu_count || gr.cpu_count.toString() === '0') {
        issues.push('CPU count not set');
      }
      if (!gr.ram || gr.ram.toString() === '0') {
        issues.push('RAM not set');
      }

      if (issues.length > 0) {
        mismatches.push({
          name: gr.name.toString(),
          sys_id: gr.sys_id.toString(),
          issues: issues
        });
      }
    }

    gs.info('=== ACCURACY VALIDATION ===');
    gs.info('CIs with potential accuracy issues: ' + mismatches.length);
    mismatches.slice(0, 20).forEach(function(m) {
      gs.info('  ' + m.name + ': ' + m.issues.join(', '));
    });
```

### Step 6: Generate Data Quality Dashboard

Score operational CIs from `SN-Aggregate` counts on `cmdb_ci`:

| Score | Weight | Count | Formula |
|-------|--------|-------|---------|
| Completeness | 0.30 | `operational_status=1^nameISEMPTY^ORsys_class_nameISEMPTY` | 100 - incomplete / operational |
| Uniqueness | 0.25 | Duplicate-name groups (`group_count`, Step 2) | 100 - 10 x groups / operational |
| Freshness | 0.25 | `operational_status=1^sys_updated_on<javascript:gs.daysAgo(30)` | 100 - stale / operational |
| Relationships | 0.20 | Orphans (Step 4) | 100 - orphans / CIs checked |

Express each ratio as a percentage, floor at 0, and take the weighted sum. Grade: A at 90 or above, B 80, C 70, D 60, otherwise F. Report each score with its counts, and list as top issues any of: completeness below 90, uniqueness below 95, freshness below 80, relationships below 70.

### Step 7: Remediate Issues

**Fix incomplete records:**
```
Tool: SN-Update-Record
Parameters:
  table_name: cmdb_ci_server
  sys_id: [ci_sys_id]
  data:
    support_group: [group_sys_id]
    os: "Red Hat Enterprise Linux 8"
    operational_status: 1
```

**Merge duplicate records:**
```
Tool: SN-Execute-Background-Script
Parameters:
  description: Merge duplicate CIs (keep newer, retire older)
  script: |
    var keepSysId = 'NEWER_CI_SYS_ID';
    var retireSysId = 'OLDER_CI_SYS_ID';

    // Move relationships from retired CI to kept CI
    var rels = new GlideRecord('cmdb_rel_ci');
    rels.addQuery('parent', retireSysId);
    rels.query();
    while (rels.next()) {
      rels.parent = keepSysId;
      rels.update();
    }

    rels = new GlideRecord('cmdb_rel_ci');
    rels.addQuery('child', retireSysId);
    rels.query();
    while (rels.next()) {
      rels.child = keepSysId;
      rels.update();
    }

    // Retire the duplicate
    var retireCi = new GlideRecord('cmdb_ci');
    if (retireCi.get(retireSysId)) {
      retireCi.operational_status = 6; // Retired
      retireCi.install_status = 7; // Retired
      retireCi.comments = 'Merged into ' + keepSysId + ' on ' + new GlideDateTime().getDisplayValue();
      retireCi.update();
      gs.info('Retired duplicate CI: ' + retireCi.name);
    }
```

**Retire stale records:**
```
Tool: SN-Update-Record
Parameters:
  table_name: cmdb_ci_server
  sys_id: [stale_ci_sys_id]
  data:
    operational_status: 6
    install_status: 7
    comments: "Retired due to staleness - not discovered in 90+ days"
```

## Tool Usage Summary

| Operation | MCP Tool | REST Endpoint |
|-----------|----------|---------------|
| Query CIs | SN-Query-Table, SN-List-CmdbCis | GET /cmdb_ci |
| Update CI | SN-Update-Record | PATCH /cmdb_ci/{id} |
| Get schema | SN-Get-Table-Schema | GET /sys_dictionary |
| Complex analysis | SN-Execute-Background-Script | N/A |
| Aggregate queries | SN-Aggregate | GET /stats/cmdb_ci |

## Best Practices

- **Automate Audits:** Schedule weekly quality reports via scheduled jobs
- **Define KPIs First:** Establish quality targets before measuring
- **Prioritize Critical CIs:** Focus on production, critical infrastructure first
- **Root Cause Analysis:** Fix the source of bad data, not just symptoms
- **Governance Process:** Establish data stewards for CI classes
- **Discovery Alignment:** Ensure discovery patterns support quality goals
- **Continuous Improvement:** Track quality trends over time

## Quality Improvement Roadmap

| Phase | Focus | Target | Timeline |
|-------|-------|--------|----------|
| 1 | Completeness | 95% | Week 1-2 |
| 2 | Duplicates | <1% | Week 3-4 |
| 3 | Staleness | <5% | Week 5-6 |
| 4 | Relationships | >80% | Week 7-8 |
| 5 | Ongoing | Maintain | Continuous |

## Troubleshooting

### Quality Score Drops Suddenly

**Symptom:** Dashboard shows significant quality decrease
**Cause:** Discovery import, bulk data load, or schema change
**Solution:** Check recent import runs in sys_import_set_run; review discovery patterns

### Cannot Find Duplicates

**Symptom:** Manual review finds duplicates not detected by scripts
**Cause:** Minor variations in naming (spaces, case, typos)
**Solution:** Use fuzzy matching or Levenshtein distance comparison

### Stale Records Keep Reappearing

**Symptom:** Same CIs repeatedly flagged as stale after remediation
**Cause:** Discovery not running or CI not in discovery scope
**Solution:** Verify discovery schedule and patterns include the CI

### Relationship Score Low Despite Mapping

**Symptom:** Relationships exist but score remains low
**Cause:** Counting only parent relationships, not child
**Solution:** Ensure query counts CIs appearing as either parent OR child

## Examples

### Example 1: Weekly Quality Report

Run the Step 6 counts on the same day each week, record the four scores, and compare them with the previous week. For delivery inside ServiceNow, schedule a CMDB Health or reporting dashboard instead of a custom email script.

### Example 2: Batch Deduplication

```
# 1. Identify duplicates
Tool: SN-Aggregate
Parameters:
  table_name: cmdb_ci
  query: operational_status=1^nameISNOTEMPTY
  group_by: name
  having: count^name^>^1

# 2. Review and approve merge candidates
# (Manual review step)

# 3. Execute merges (batch)
Tool: SN-Execute-Background-Script
Parameters:
  description: Batch merge approved duplicates
  script: |
    var merges = [
      { keep: 'sys_id_1', retire: 'sys_id_2' },
      { keep: 'sys_id_3', retire: 'sys_id_4' }
    ];

    merges.forEach(function(m) {
      // [Merge logic from Step 7]
    });
```

### Example 3: Completeness Remediation Campaign

```
# 1. Export incomplete records
Tool: SN-Query-Table
Parameters:
  table_name: cmdb_ci_server
  query: operational_status=1^support_groupISEMPTY
  fields: sys_id,name,ip_address,os

# 2. Assign to teams for remediation
# (Route to support groups based on naming/IP patterns)

# 3. Batch update when teams provide data
Tool: SN-Update-Record
Parameters:
  table_name: cmdb_ci_server
  sys_id: [ci_sys_id]
  data:
    support_group: [group_sys_id]

# 4. Re-run completeness audit to verify
```

## Related Skills

- `ci-discovery` - CI creation and classification
- `relationship-mapping` - Managing CI relationships
- `impact-analysis` - Using quality CMDB for impact analysis
- `service-graph-diagnosis` - Diagnose topology and discovery quality gaps

## References

- [ServiceNow CMDB Health](https://docs.servicenow.com/bundle/utah-servicenow-platform/page/product/configuration-management/concept/cmdb-health.html)
- [CMDB Data Manager](https://docs.servicenow.com/bundle/utah-servicenow-platform/page/product/configuration-management/concept/cmdb-data-manager.html)
- [ServiceNow Identification and Reconciliation](https://docs.servicenow.com/bundle/utah-servicenow-platform/page/product/configuration-management/concept/c_IdentificationReconciliation.html)
- [ITIL Configuration Management](https://www.itil.org)
- [Gartner CMDB Best Practices](https://www.gartner.com)
