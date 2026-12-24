---
name: deployment-workflow
version: 1.1.1
description: "Promote changes between instances: update set export, import, preview, conflicts, validation, and back-out. Use when moving configuration or data records to another instance."
author: Happy Technologies LLC
tags: [admin, deployment, update-set, migration, promotion, rollback, devops]
platforms: [claude-code, claude-desktop, chatgpt, cursor, any]
tools:
  mcp:
    - SN-Clone-Update-Set
    - SN-Move-Records-To-Update-Set
    - SN-Inspect-Update-Set
    - SN-Upsert-Records
    - SN-Query-Table
    - SN-Create-Record
    - SN-Update-Record
    - SN-Execute-Background-Script
  rest:
    - /api/now/table/sys_update_set
    - /api/now/table/sys_update_xml
    - /api/now/table/sys_remote_update_set
    - /api/now/table/sys_update_set_source
  native:
    - Bash
    - Read
    - Write
complexity: advanced
estimated_time: 30-90 minutes
---

# Deployment Workflow

## Overview

This skill provides a complete framework for deploying ServiceNow configurations between instances (Dev → Test → Prod). It covers the entire deployment lifecycle:

- Pre-deployment validation and preparation
- Update set export and import processes
- Preview and conflict resolution strategies
- Post-deployment validation
- Back-out procedures for failed deployments

**When to use:** When promoting configuration changes through the SDLC pipeline or migrating customizations between ServiceNow instances.

**Who should use this:** Administrators, DevOps engineers, and developers responsible for ServiceNow deployments.

## Prerequisites

- **Roles:** `admin` or `update_set_admin` on both source and target instances
- **Access:** sys_update_set, sys_update_xml, sys_remote_update_set tables
- **Server:** Happy Platform MCP 7.3.1 or later for `SN-Upsert-Records`. If the tool is not listed, say so; do not
  replace it with a background script without approval.
- **Environment:** Properly configured instance connections (for automated retrieval)
- **Related Skills:** `update-set-management` should be completed first

## Deployment Pipeline Overview

```
┌─────────────┐     ┌─────────────┐     ┌─────────────┐
│     DEV     │────►│    TEST     │────►│    PROD     │
│  (develop)  │     │  (validate) │     │  (release)  │
└─────────────┘     └─────────────┘     └─────────────┘
      │                   │                   │
      ▼                   ▼                   ▼
   Create             Preview              Preview
   Update Set         & Test               & Commit
   Complete           Commit               Validate
   Export             Validate
```

## Procedure

### Phase 1: Pre-Deployment Validation

#### Step 1.1: Inspect Update Set Contents

Before deployment, thoroughly review what will be deployed.

**Using MCP:**
```
Tool: SN-Inspect-Update-Set
Parameters:
  update_set: <update_set_sys_id>
  instance: dev
```

**Detailed Content Query:**
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_update_xml
  query: update_set=<update_set_sys_id>
  fields: name,type,target_name,action,sys_created_on,sys_created_by
  limit: 500
  instance: dev
```

`SN-Inspect-Update-Set` returns the set's name and state, `total_records`, `ready_to_deploy` (true only when the state is `complete`), and one entry per type with its count and up to 10 names. For example:

| Type | Count |
|------|-------|
| Business Rule | 5 |
| UI Policy | 3 |
| Script Include | 2 |
| UI Action | 1 |

#### Step 1.2: Validate Configuration Quality

Check for common deployment issues.

**Script Validation:**
```
Tool: SN-Execute-Background-Script
Parameters:
  script: |
    var updateSetId = '<update_set_sys_id>';
    var issues = [];

    // Check for hardcoded sys_ids in quoted script literals (potential issue)
    var gr = new GlideRecord('sys_update_xml');
    gr.addQuery('update_set', updateSetId);
    gr.query();

    while (gr.next()) {
      if (/['"][0-9a-f]{32}['"]/.test(String(gr.payload))) {
        issues.push('Potential hardcoded sys_id in: ' + gr.name);
      }
    }

    // Check for instance-specific URLs
    var gr2 = new GlideRecord('sys_update_xml');
    gr2.addQuery('update_set', updateSetId);
    gr2.addQuery('payload', 'CONTAINS', '.service-now.com');
    gr2.query();

    if (gr2.getRowCount() > 0) {
      issues.push('WARNING: ' + gr2.getRowCount() + ' records contain instance-specific URLs');
    }

    gs.info('Validation Issues: ' + JSON.stringify(issues));
  description: Pre-deployment validation check
  instance: dev
```

#### Step 1.3: Document Dependencies

Identify and document update set dependencies.

**Check for Related Update Sets:**
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_update_set
  query: parent=<update_set_sys_id>^ORbase_update_set=<update_set_sys_id>
  fields: name,sys_id,state,description
  instance: dev
```

**Dependency Documentation Template:**
```
UPDATE SET: PROJ123-FEAT-CustomerPortal-v1
DEPENDS ON:
  1. PROJ123-BASE-TableSchema-v1 (must be deployed first)
  2. PROJ123-DATA-ReferenceData-v1 (required reference data)
CONFLICTS WITH:
  - None identified
NOTES:
  - Requires system property: com.glide.custom.portal.enabled=true
```

### Phase 2: Export Update Set

#### Step 2.1: Complete the Update Set

Ensure update set is marked complete before export.

**Using MCP:**
```
Tool: SN-Update-Record
Parameters:
  table_name: sys_update_set
  sys_id: <update_set_sys_id>
  data:
    state: complete
  instance: dev
```

#### Step 2.2: Clone as a Reference Copy (Optional)

Keep a copy of exactly what was shipped. The clone holds the new versions of the records, so deploying it does not undo anything; to undo a commit, see Phase 7.

**Using MCP:**
```
Tool: SN-Clone-Update-Set
Parameters:
  source_update_set_id: <update_set_sys_id>
  new_name: "PROJ123-FEAT-CustomerPortal-v1-BACKUP-20260206"
  instance: dev
```

#### Step 2.3: Export Options

**Option A: XML Export (Manual)**
1. Navigate to System Update Sets → Local Update Sets
2. Open the update set
3. Related Links → Export to XML
4. Save the XML file

**Option B: Automated Remote Instance Retrieval**
If instances are connected, check the update source on the target; retrieval itself is started in the target instance UI (Step 3.1):
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_update_set_source
  fields: name,url,active
  instance: test
```

### Phase 3: Import to Target Instance

#### Step 3.1: Import Update Set

**Option A: XML Import (Manual)**
1. On target instance: System Update Sets → Retrieved Update Sets
2. Import Update Set from XML
3. Select the exported XML file
4. Click Upload

**Option B: Remote Retrieval (Connected Instances)**
1. On target instance: System Update Sets → Update Sources
2. Select the source instance
3. Click Retrieve Update Sets
4. Select the update set to retrieve

#### Step 3.2: Verify Import Success

**Check Retrieved Update Set:**
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_remote_update_set
  query: name=<update_set_name>
  fields: sys_id,name,state,remote_sys_id,description,update_set
  instance: test
```

**States:**
| State | Meaning |
|-------|---------|
| loading | Import in progress |
| loaded | Ready for preview |
| previewing | Preview in progress |
| previewed | Ready for commit once problems are resolved |
| committing | Commit in progress |
| committed | Successfully applied |
| partial | Partially committed |
| backedout | Backed out |

### Phase 4: Preview and Conflict Resolution

#### Step 4.1: Preview Update Set

Preview identifies potential conflicts before committing.

**Initiate Preview (Manual):**
1. Open the retrieved update set
2. Click "Preview Update Set"
3. Wait for preview to complete

**Check Preview Status:**
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_remote_update_set
  query: name=<update_set_name>
  fields: name,state,collisions,inserted,updated,deleted
  instance: test
```

#### Step 4.2: Analyze Conflicts

**Query Preview Problems:**
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_update_preview_problem
  query: remote_update_set=<remote_update_set_sys_id>
  fields: description,type,status
  limit: 100
  instance: test
```

`type` is `error` or `warning`. `status` is empty while unresolved, `ignored` after "Accept remote update", and `skipped` after "Skip remote update".

**Common Problems and Resolution:**

| Problem | Description | Resolution |
|---------|-------------|------------|
| Collision | Same record modified in target | Choose which version to keep |
| Missing Reference | Referenced record doesn't exist | Create dependency or skip |
| Validation Error | Script/config validation failed | Fix source and re-export |
| Permission Issue | Insufficient rights to modify | Grant necessary permissions |

#### Step 4.3: Resolve Conflicts

Resolve each problem on the retrieved update set in the UI:

- **Accept remote update** - the source instance wins
- **Skip remote update** - the target instance keeps its version

These are UI actions that run platform logic. Do not write the `status` field directly with `SN-Update-Record` or a script.

### Phase 5: Commit Update Set

#### Step 5.1: Final Validation

Before committing, verify all conflicts are resolved.

**Check for Unresolved Problems:**
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_update_preview_problem
  query: remote_update_set=<remote_update_set_sys_id>^statusISEMPTY
  fields: description,type
  instance: test
```

If count > 0, resolve all problems before proceeding.

#### Step 5.2: Commit the Update Set

**Commit (Manual):**
1. Open the retrieved update set
2. Verify state is "Previewed" and no unresolved conflicts
3. Click "Commit Update Set"
4. Monitor progress

**Verify Commit Success:**
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_remote_update_set
  query: name=<update_set_name>
  fields: name,state,commit_date,update_set
  instance: test
```

Expected state: `committed`. `update_set` is the local update set the commit created; Phases 6 and 7 use its sys_id.

### Phase 6: Post-Deployment Validation

#### Step 6.1: Verify Deployed Records

**Check Committed Changes:**
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_update_version
  query: source=<local_update_set_sys_id>^state=current
  fields: name,type,state,action
  limit: 100
  instance: test
```

#### Step 6.2: Functional Testing

**Create Test Checklist:**
```
Tool: SN-Create-Record
Parameters:
  table_name: change_task
  data:
    change_request: <change_request_sys_id>
    change_task_type: testing
    short_description: "Post-Deployment Testing: <update_set_name>"
    description: |
      Deployment Validation Checklist:

      [ ] Business Rules execute correctly
      [ ] UI Policies display/hide fields correctly
      [ ] ACLs enforce proper access
      [ ] Forms render without errors
      [ ] Scripts run without errors
      [ ] Integration points functional
      [ ] No console errors in browser
    assigned_to: <tester_sys_id>
  instance: test
```

#### Step 6.3: Deploy Data Records Update Sets Do Not Carry

Update sets capture configuration, not data such as groups, CIs, or reference rows. Deploy those with `SN-Upsert-Records`, matched on key fields, so the same manifest can be applied to each environment. Run it with `dry_run: true` first (the default is false), review `would_create`, `would_update`, and `refused`, then run again with `dry_run: false`.

```
Tool: SN-Upsert-Records
Parameters:
  table_name: sys_user_group
  key_fields: [name]
  records:
    - name: Portal Support
      description: Fulfills customer portal requests
    - name: Portal Approvers
      description: Approves customer portal requests
  dry_run: true
  instance: test
```

One call takes up to 100 records, reference fields take sys_ids, and there is no rollback.

#### Step 6.4: Monitor System Logs

**Check for Errors After Deployment:**
```
Tool: SN-Query-Table
Parameters:
  table_name: syslog
  query: level=2^sys_created_on>javascript:gs.hoursAgo(1)
  fields: message,source,sys_created_on
  limit: 50
  instance: test
```

### Phase 7: Rollback Procedures

#### Step 7.1: When to Rollback

**Rollback Indicators:**
- Critical functionality broken
- System performance degraded
- Unexpected errors in logs
- Business process failures

#### Step 7.2: Immediate Rollback Options

**Option A: Back Out the Update Set**

Open the local update set that the commit created (`update_set` on the retrieved update set) and use the "Back Out" related link. Review first what it will touch:

```
Tool: SN-Query-Table
Parameters:
  table_name: sys_update_version
  query: source=<local_update_set_sys_id>
  fields: name,type,action,state
  limit: 500
  instance: test
```

**Option B: Revert Individual Records**

A record's versions are named `<table_name>_<record_sys_id>`:

```
Tool: SN-Query-Table
Parameters:
  table_name: sys_update_version
  query: name=<table_name>_<record_sys_id>^ORDERBYDESCsys_recorded_at
  fields: sys_id,state,source,sys_recorded_at
  limit: 10
  instance: test
```

Open the earlier version in the UI and use "Revert to this version".

**Option C: Ship a Fix Forward**

Correct the records in the source instance and deploy a new update set through the same pipeline.

#### Step 7.3: Document Rollback

```
Tool: SN-Create-Record
Parameters:
  table_name: sys_update_set
  data:
    name: "ROLLBACK-PROJ123-FEAT-CustomerPortal-v1-20260206"
    description: |
      ROLLBACK RECORD

      Original Update Set: PROJ123-FEAT-CustomerPortal-v1
      Deployed: 2026-02-06 14:00 UTC
      Rolled Back: 2026-02-06 16:30 UTC

      Reason: [Document the failure reason]

      Records Affected:
      - [List affected records]

      Resolution:
      - [Document fix approach]
    state: complete
  instance: test
```

## Deployment Checklist

### Pre-Deployment
- [ ] Update set reviewed and contents validated
- [ ] No hardcoded sys_ids or instance URLs
- [ ] Dependencies identified and documented
- [ ] Back-out plan documented
- [ ] Change request approved (if required)

### During Deployment
- [ ] Update set imported successfully
- [ ] Preview completed without errors
- [ ] All conflicts reviewed and resolved
- [ ] Commit completed successfully

### Post-Deployment
- [ ] All records committed verified
- [ ] Functional testing completed
- [ ] No new errors in system logs
- [ ] Stakeholders notified of deployment
- [ ] Documentation updated

## Tool Usage Summary

| Operation | MCP Tool | Purpose |
|-----------|----------|---------|
| Inspect | SN-Inspect-Update-Set | Review update set contents |
| Clone | SN-Clone-Update-Set | Keep a copy of what was shipped |
| Move Records | SN-Move-Records-To-Update-Set | Fix records in wrong set |
| Query | SN-Query-Table | Check states and conflicts |
| Update | SN-Update-Record | Update set states |
| Upsert | SN-Upsert-Records | Deploy data records by key fields |
| Script | SN-Execute-Background-Script | Complex validation |

## Best Practices

- **Always Preview First:** Never commit without previewing
- **Know the Back-Out Path:** Confirm "Back Out" is acceptable for this change before committing
- **Document Everything:** Record all decisions and conflict resolutions
- **Test Thoroughly:** Complete functional testing in each environment
- **Deploy in Order:** Follow DEV → TEST → PROD pipeline strictly
- **Schedule Wisely:** Deploy during low-usage periods
- **Have a Rollback Plan:** Know how to revert before deploying
- **Notify Stakeholders:** Communicate deployment windows and status

## Troubleshooting

### Preview Hangs or Times Out

**Cause:** Large update set or complex dependencies
**Solution:**
1. Split update set into smaller pieces
2. Increase system job timeout
3. Schedule preview during off-hours

### Commit Fails with Errors

**Cause:** Validation errors in scripts or missing dependencies
**Solution:**
1. Review error messages in logs
2. Fix issues in source instance
3. Re-export and re-import update set

### Missing References After Commit

**Cause:** Referenced records not included in update set
**Solution:**
1. Export missing records in separate update set
2. Deploy data records with `SN-Upsert-Records` (Step 6.3)
3. Deploy dependency update set first

### Performance Degradation After Deployment

**Cause:** Inefficient scripts or queries in deployed code
**Solution:**
1. Review business rules and script includes
2. Check for unnecessary queries in loops
3. Add proper indexing for new fields
4. Consider rollback if severe

## Related Skills

- `update-set-management` - Creating and managing update sets
- `batch-operations` - Bulk record operations for deployment
- `script-execution` - Background script execution for validation
- `change-management` - Change process for production deployments

## References

- [ServiceNow Update Sets](https://docs.servicenow.com/bundle/utah-application-development/page/build/system-update-sets/concept/system-update-sets.html)
- [Retrieved Update Sets](https://docs.servicenow.com/bundle/utah-application-development/page/build/system-update-sets/task/retrieve-update-sets.html)
- [Preview and Commit](https://docs.servicenow.com/bundle/utah-application-development/page/build/system-update-sets/task/preview-update-set.html)
