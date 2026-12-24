---
name: acl-management
version: 1.1.1
description: "Use when reviewing, designing or debugging ServiceNow ACLs: access denied problems, table, row and field security, and role requirements."
author: Happy Technologies LLC
tags: [security, acl, access-control, permissions, authorization, rbac]
platforms: [claude-code, claude-desktop, chatgpt, cursor, any]
tools:
  mcp:
    - SN-Query-Table
    - SN-Aggregate
    - SN-Execute-Background-Script
    - SN-Get-Table-Schema
  rest:
    - /api/now/table/sys_security_acl
    - /api/now/table/sys_security_acl_role
    - /api/now/table/sys_user_has_role
    - /api/now/table/sys_user_grmember
  native:
    - Bash
complexity: advanced
estimated_time: 30-60 minutes
---

# ACL Management

## Overview

Access Control Lists (ACLs) are the foundation of ServiceNow security. This skill covers:

- Understanding ACL structure and inheritance hierarchy
- Designing new ACLs for tables, fields, and records
- Modifying existing ACL rules safely
- Troubleshooting permission issues
- ACL debugging techniques and tools
- Best practices for role-based access control

**When to use:**
- Setting up security for new tables or applications
- Troubleshooting "access denied" issues
- Implementing field-level security
- Auditing and reviewing existing permissions
- Implementing row-level security (query conditions)

## Prerequisites

- **Roles:** `admin` to read ACLs; `security_admin`, elevated in the UI, to create or change them
- **Access:** sys_security_acl, sys_security_acl_role tables
- **Server:** Happy Platform MCP 7.3.1 or later for `SN-Aggregate` and `SN-Upsert-Records`. If a tool is not listed,
  say so; do not replace it with a background script without approval.
- **Knowledge:** Understanding of ServiceNow roles and user groups
- **Plugins:** Core platform (ACLs are built-in)

## ACL Fundamentals

### ACL Names

| Name | Protects |
|------|----------|
| `incident` (field "None") | The record: whether the table and its rows are accessible |
| `incident.*` | Every field that has no more specific rule; it does not protect rows |
| `incident.state` | One field |

Access to a field needs both a table ACL and a field ACL to pass.

### ACL Operations

| Operation | Purpose | Common Use |
|-----------|---------|------------|
| `read` | View records/fields | List, form display |
| `write` | Modify records/fields | Form editing |
| `create` | Insert new records | New record creation |
| `delete` | Remove records | Record deletion |
| `execute` | Run scripts/actions | UI actions, processors |

### ACL Evaluation Order

For `incident.state`, rules are matched from most to least specific:

```
Table ACLs:  incident -> task (parent) -> *
Field ACLs:  incident.state -> task.state -> *.state -> incident.* -> task.* -> *.*
```

1. **Deny-Unless first:** a `decision_type` `deny` ACL denies everyone who does not meet it, and grants nothing by itself.
   All matching Deny-Unless ACLs must pass.
2. **Inside one ACL:** security attribute, role (any one of the listed roles), condition, and script must all pass.
3. **Same name, several Allow-If ACLs:** passing any one is enough. Adding another Allow-If ACL therefore widens
   access; use a Deny-Unless ACL to restrict access that an existing rule grants.
4. **More specific wins:** a user who passes a specific rule is not checked against broader ones, so a new rule can
   widen access as well as narrow it. Test with an impersonated user.
5. **Default:** with the property `glide.sm.default_mode` set to `deny`, objects that match only the `*` table ACLs
   are available to admins only.
6. **Admin:** users with `admin` pass any ACL that has `admin_overrides` set. With it cleared they still pass role
   checks, so only a condition or script can keep them out.

## Procedure

### Phase 1: Understanding Existing ACLs

#### 1.1 Query ACLs for a Table

**Find all ACLs for a specific table:**
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_security_acl
  query: nameLIKEincident
  fields: name,operation,type,decision_type,condition,script,active
  limit: 50
```

**Find ACLs by operation type:**
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_security_acl
  query: name=incident^operation=write
  fields: name,operation,decision_type,admin_overrides,condition,script,active
  limit: 20
```

#### 1.2 Discover ACL Structure

**Get the ACL table schema:**
```
Tool: SN-Get-Table-Schema
Parameters:
  table_name: sys_security_acl
```

**Key ACL Fields:**

| Field | Type | Purpose |
|-------|------|---------|
| `name` | String | Table, Table.field or Table.* |
| `operation` | Reference | read, write, create, delete, execute |
| `type` | Reference | record, client_callable_script_include, REST_Endpoint, ... |
| `decision_type` | Choice | `allow` (Allow-If) or `deny` (Deny-Unless) |
| `condition` | Condition | Filter conditions for row-level security |
| `script` | Script | Advanced condition logic |
| `admin_overrides` | Boolean | Allow admin bypass |
| `active` | Boolean | ACL is enforced |
| `advanced` | Boolean | Uses script conditions |

#### 1.3 Check ACL Role Requirements

**Find roles required for an ACL:**
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_security_acl_role
  query: sys_security_acl.name=incident.*^sys_security_acl.operation=write
  fields: sys_security_acl.name,sys_security_acl.operation,sys_user_role.name
  limit: 20
```

### Phase 2: Creating New ACLs

**The MCP record tools cannot write ACLs.** Creating or changing `sys_security_acl` or `sys_security_acl_role` needs
the elevated `security_admin` role, and API sessions are not elevated: `SN-Create-Record`, `SN-Update-Record`, and
`SN-Upsert-Records` are refused with `403 ... ACL Exception`. Do not work around this with a background script; the
elevation step is the control. Give the user the values below to enter:

1. Select the right application scope and update set.
2. In the user menu, choose **Elevate role** and select `security_admin`.
3. Open **System Security > Access Control (ACL)**, select **New**, and add roles in the **Requires role** list.

Then read the result back with `SN-Query-Table`. An ACL with no role, condition, script, or security attribute denies
access.

#### 2.1 Table-Level ACL

```yaml
name: u_custom_table          # table name alone protects the records
operation: read
type: record
decision_type: allow
admin_overrides: true
active: true
description: "Read access to custom table"
requires_role: [u_custom_table_user]
```

#### 2.2 Field-Level ACL

```yaml
name: u_custom_table.ssn_number
operation: read
type: record
admin_overrides: false
active: true
description: "Restrict SSN field to members of one group"
requires_role: [hr_admin, security_admin]   # any one of these roles passes
script: |
  // Administrators pass role checks, so require the group membership too
  answer = gs.getUser().isMemberOf('<authorized_group_name>');
```

#### 2.3 Row-Level ACL (Condition-Based)

```yaml
name: u_custom_table
operation: read
type: record
condition: "opened_by=javascript:gs.getUserID()"
admin_overrides: true
active: true
description: "Users can only read their own records"
```

#### 2.4 Script-Based ACL

Select **Advanced** to edit the script:

```javascript
// Allow write if user is the owner OR is in the assigned group
var userId = gs.getUserID();
var userGroups = gs.getUser().getMyGroups();

if (current.owner == userId) {
  answer = true;
} else if (userGroups.indexOf(current.assignment_group.toString()) >= 0) {
  answer = true;
} else {
  answer = false;
}
```

### Phase 3: Modifying ACLs Safely

#### 3.1 Change Without Opening a Gap

- Make and test the change on a non-production instance, then move it with its update set.
- Do not deactivate a rule to edit it: while it is inactive, broader rules (or no rule) apply, which can expose data.
- Note the current values first so that the change can be reverted.

#### 3.2 Add/Remove Role Requirements

Edit the **Requires role** list on the ACL form (elevated). Each extra role on the same ACL widens access, because any
one of the roles is enough. Review the current list with:

```
Tool: SN-Query-Table
Parameters:
  table_name: sys_security_acl_role
  query: sys_security_acl=[acl_sys_id]
  fields: sys_user_role.name
```

### Phase 4: Troubleshooting Permission Issues

#### 4.1 Identify the Blocking ACL

**Enable ACL debugging (in the UI):** open **System Security > Debugging > Debug Security Rules**, then impersonate
the affected user and reload the list or form. Each rule that was evaluated is listed with its result. Access Analyzer,
where installed, shows the same without impersonation.

**Check user's roles:**
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_user_has_role
  query: user=[user_sys_id]^role.name!=snc_internal
  fields: role.name,granted_by,inherited
  limit: 50
```

**Check user's groups:**
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_user_grmember
  query: user=[user_sys_id]
  fields: group.name,group.sys_id
  limit: 50
```

#### 4.2 Trace ACL Evaluation

**Find which ACLs match.** List the table, its parents, and `*`, each with the field and `.*` variants:
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_security_acl
  query: nameINincident,incident.state,incident.*,task,task.state,task.*,*,*.state,*.*^operation=write^active=true
  fields: sys_id,name,type,decision_type,admin_overrides,condition,script,applies_to
  limit: 100
```

**Then read their roles:**
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_security_acl_role
  query: sys_security_aclIN[acl_sys_id_1],[acl_sys_id_2]
  fields: sys_security_acl.name,sys_user_role.name
  limit: 200
```

#### 4.3 Test User Access

**Check if user has required roles:**
```
Tool: SN-Execute-Background-Script
Parameters:
  script: |
    var userId = '[user_sys_id]';
    var requiredRoles = ['itil', 'incident_manager'];

    var user = new GlideRecord('sys_user');
    user.get(userId);

    gs.info('Checking roles for: ' + user.user_name);

    for (var i = 0; i < requiredRoles.length; i++) {
      var hasRole = new GlideRecord('sys_user_has_role');
      hasRole.addQuery('user', userId);
      hasRole.addQuery('role.name', requiredRoles[i]);
      hasRole.query();

      if (hasRole.hasNext()) {
        gs.info('  HAS: ' + requiredRoles[i]);
      } else {
        gs.warn('  MISSING: ' + requiredRoles[i]);
      }
    }
  description: "Check user role membership"
```

#### 4.4 Common Permission Issues

**Issue: User can see table but not specific records**
```
# Check for row-level ACL conditions
Tool: SN-Query-Table
Parameters:
  table_name: sys_security_acl
  query: name=[table_name]^operation=read^conditionISNOTEMPTY
  fields: name,condition,script
```

**Issue: User can read but not write**
```
# Compare read vs write ACLs
Tool: SN-Query-Table
Parameters:
  table_name: sys_security_acl
  query: nameLIKE[table_name]^operationINread,write
  fields: name,operation,condition
  limit: 20
```

**Issue: Field is read-only unexpectedly**
```
# Check field-level ACLs
Tool: SN-Query-Table
Parameters:
  table_name: sys_security_acl
  query: name=[table_name].[field_name]^operation=write
  fields: name,operation,condition,active
```

### Phase 5: ACL Debugging Tools

#### 5.1 Security Diagnostic Tool

**Run security diagnostic for a record as a specific user.** The script impersonates the user, so it needs the global
scope; keep the `finally` block so that the session is restored. It only reads.
```
Tool: SN-Execute-Background-Script
Parameters:
  script: |
    var table = 'incident';
    var sysId = '[record_sys_id]';
    var userId = '[user_sys_id]';

    var user = new GlideRecord('sys_user');
    user.get(userId);

    var session = gs.getSession();
    var originalUser = session.impersonate(user.getValue('user_name')); // do not name it "previous"
    try {
      var gr = new GlideRecord(table);
      gr.get(sysId);

      gs.info('Security Diagnostic for ' + table + '/' + sysId + ' as ' + gs.getUserName());
      gs.info('  Can Read: ' + gr.canRead());
      gs.info('  Can Write: ' + gr.canWrite());
      gs.info('  Can Delete: ' + gr.canDelete());

      // Check field-level access
      var elements = ['state', 'priority', 'assigned_to'];
      for (var i = 0; i < elements.length; i++) {
        var field = elements[i];
        gs.info('  Field ' + field + ' - canRead: ' + gr[field].canRead() +
                ', canWrite: ' + gr[field].canWrite());
      }
    } finally {
      session.impersonate(originalUser);
    }
  description: "Run security diagnostic on record"
```

#### 5.2 ACL Rule Analyzer

**Analyze all ACLs for conflicts:**
```
Tool: SN-Execute-Background-Script
Parameters:
  script: |
    var table = 'incident';
    var analysis = {
      table_acls: [],
      field_acls: [],
      potential_conflicts: []
    };

    var acl = new GlideRecord('sys_security_acl');
    acl.addQuery('name', table).addOrCondition('name', 'STARTSWITH', table + '.');
    acl.addQuery('active', true);
    acl.orderBy('name');
    acl.query();

    while (acl.next()) {
      var aclInfo = {
        name: acl.name.toString(),
        operation: acl.operation.toString(),
        has_condition: acl.condition.toString() !== '',
        has_script: acl.advanced.toString() === 'true'
      };

      if (acl.name.toString().indexOf('.') === -1) {
        analysis.table_acls.push(aclInfo);
      } else {
        analysis.field_acls.push(aclInfo);
      }
    }

    // Check for potential issues
    if (analysis.table_acls.length === 0) {
      analysis.potential_conflicts.push('No table-level ACL - access comes from a parent table ACL or the * ACLs');
    }

    gs.info('ACL Analysis for ' + table + ':\n' + JSON.stringify(analysis, null, 2));
  description: "Analyze ACLs for conflicts and issues"
```

#### 5.3 Role Elevation Check

**Find users with potentially dangerous role combinations** (for example `admin` + `soap`, or `security_admin` +
`personalize_dictionary`). One grouped count returns each user's matching roles; report the users that have both roles
of a pair:
```
Tool: SN-Aggregate
Parameters:
  table_name: sys_user_has_role
  query: user.active=true^role.nameINadmin,soap,security_admin,personalize_dictionary
  group_by: user.user_name,role.name
```

## Best Practices

### Design Principles

1. **Principle of Least Privilege:** Grant minimum access needed
2. **Role-Based Access:** Use roles, not individual users
3. **Inherit When Possible:** Use table-level ACLs as baseline
4. **Document Everything:** Add descriptions to all ACLs
5. **Test Thoroughly:** Verify with multiple user roles

### Common Patterns

**Pattern 1: Owner + Group Access**
```
# Encoded condition; DYNAMIC with this sys_id is the "One of My Groups" filter
opened_by=javascript:gs.getUserID()^ORassignment_groupDYNAMICd6435e965f510100a9ad2572f2b47744
```

**Pattern 2: Hierarchical Access**
```javascript
// Managers can see their team's records
var report = new GlideRecord('sys_user');
report.addQuery('manager', gs.getUserID());
report.query();
var team = [gs.getUserID()];
while (report.next()) team.push(report.getUniqueValue());
answer = team.indexOf(current.getValue('opened_by')) >= 0;
```

**Pattern 3: Time-Based Access**
```javascript
// Only allow access during business hours
var now = new GlideDateTime();
var hour = parseInt(now.getLocalTime().getByFormat('HH'), 10); // user's time zone
answer = (hour >= 8 && hour < 18);
```

## Tool Usage Summary

| Operation | How | Endpoint |
|-----------|-----|----------|
| Query ACLs | SN-Query-Table | GET /sys_security_acl |
| Create or change ACLs and roles | UI with elevated `security_admin` | - |
| Audit role combinations | SN-Aggregate | GET /api/now/stats/sys_user_has_role |
| Diagnose access | SN-Execute-Background-Script | POST /sys.scripts.do |
| Check Schema | SN-Get-Table-Schema | GET /sys_dictionary |

## Troubleshooting

### ACL Not Being Evaluated

**Symptom:** Changes to ACL have no effect
**Cause:** The ACL is inactive, its name or operation does not match, or another rule grants access first
**Solution:** List the matching ACLs (step 4.2), then start a new impersonation of the affected user and check with
**Debug Security Rules**. No manual cache flush is needed.

### Admin Can't Access Record

**Symptom:** Admin role blocked from record
**Cause:** ACL has admin_overrides=false
**Solution:**
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_security_acl
  query: name=[table]^admin_overrides=false
  fields: name,operation,admin_overrides
```

### Script ACL Always Fails

**Symptom:** Script-based ACL never grants access
**Cause:** Script error or incorrect answer variable
**Solution:**
- Verify script sets `answer = true` or `answer = false`
- Check for script errors in syslog
- Ensure `advanced = true` is set

### Role Not Granting Access

**Symptom:** User has role but still denied
**Cause:** A condition, script, or security attribute fails, a Deny-Unless ACL fails, or the table ACL is not passed
**Solution:**
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_security_acl_role
  query: sys_security_acl=[acl_sys_id]
  fields: sys_user_role.name
```
Any one of the listed roles satisfies the role requirement; the condition and script must also pass.

## Examples

Enter these in the ACL form with `security_admin` elevated (see Phase 2).

### Example 1: Secure a Custom Table

```yaml
- name: u_employee_data
  operation: read
  type: record
  admin_overrides: true
  description: "Base read access to employee data"
  requires_role: [hr_user]
- name: u_employee_data
  operation: write
  type: record
  admin_overrides: true
  description: "Write access to employee data - HR admins only"
  requires_role: [hr_admin]
```

Add `create` and `delete` ACLs the same way, then check for other ACLs on the table that would also grant access.

### Example 2: Field-Level SSN Protection

```yaml
name: u_employee_data.ssn
operation: read
type: record
admin_overrides: false
description: "SSN access restricted - security clearance required"
requires_role: [u_security_cleared]
script: |
  // Administrators pass role checks, so require the group membership too
  answer = gs.getUser().isMemberOf('<cleared_group_name>');
```

## Related Skills

- `audit-compliance` - Auditing ACL changes
- `incident-response` - Responding to access violations
- `data-classification` - Identifying what needs protection
- `user-provisioning` - Managing user roles

## References

- [ServiceNow ACL Documentation](https://docs.servicenow.com/bundle/utah-platform-administration/page/administer/security/concept/access-control-rules.html)
- [ACL Debugging](https://docs.servicenow.com/bundle/utah-platform-administration/page/administer/security/task/debug-access-control-rules.html)
- [Security Best Practices](https://developer.servicenow.com/dev.do#!/guides/utah/now-platform/security-best-practices)
- [Role-Based Access Control](https://www.nist.gov/news-events/news/2010/06/nist-releases-guidelines-role-based-access-control)
