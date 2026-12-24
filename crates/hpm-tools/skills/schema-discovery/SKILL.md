---
name: schema-discovery
version: 1.0.2
description: Explore table schemas, fields, and relationships. Use when you need field names, types, choice values, or references before querying or scripting an unfamiliar table.
author: Happy Technologies LLC
tags: [admin, schema, tables, discovery, metadata, development]
platforms: [claude-code, claude-desktop, chatgpt, cursor, any]
tools:
  mcp: [SN-Get-Table-Schema, SN-List-Available-Tables, SN-Discover-Table-Schema, SN-Explain-Field, SN-Query-Table]
  rest: [/api/now/table/sys_dictionary, /api/now/table/sys_db_object, /api/now/table/sys_documentation]
  native: [Bash, Read]
complexity: intermediate
estimated_time: 10-30 minutes
---

# Schema Discovery

## Overview

Schema discovery is the foundation of effective ServiceNow development. This skill teaches you how to explore table structures, understand field types, discover relationships between tables, and document your findings for development work.

- **What problem does it solve?** Eliminates guesswork when working with unfamiliar tables, prevents field type errors, and reveals hidden relationships between ServiceNow entities
- **Who should use this skill?** Developers, administrators, and integrators who need to understand ServiceNow data structures before creating queries, scripts, or integrations
- **What are the expected outcomes?** Complete understanding of table schemas, field configurations, reference relationships, and proper field usage

## Prerequisites

- Required ServiceNow roles: `admin` or `personalize_dictionary` (for full schema access)
- Read access to `sys_dictionary`, `sys_db_object`, and `sys_documentation` tables
- Basic understanding of ServiceNow table hierarchy and field types
- Related skills: None required (this is foundational)

## Procedure

### Step 1: Discover Available Tables

Start by exploring what tables are available in your ServiceNow instance. Tables are organized into categories based on their function.

**If using MCP tools:**
```
Tool: SN-List-Available-Tables
Parameters:
  category: core_itsm
```

The tool lists the server's built-in set of common tables, not every table on the instance. Available categories:
- `core_itsm` - Incident, Change, Problem and their tasks
- `cmdb` - Configuration Management Database tables
- `service_catalog` - Catalog items, categories, requests, requested items
- `platform` - Users, groups, dictionary, system properties
- `all` (or no category) - Every built-in table

For custom or other tables, query `sys_db_object` with `SN-Query-Table`.

**If using REST API:**
```bash
GET /api/now/table/sys_db_object?sysparm_query=super_class.name=task^ORsuper_class.name=cmdb_ci&sysparm_fields=name,label,super_class&sysparm_limit=50
```

**Decision Points:**
- If looking for ITSM tables → Use category `core_itsm`
- If exploring CMDB → Use category `cmdb`
- If working on custom app → Query `sys_db_object` by scope prefix

### Step 2: Get Table Schema

Once you identify the table, retrieve its schema.

For common built-in tables `SN-Get-Table-Schema` returns a short cached summary (label, key and display fields, required and common fields). For other tables it reads the dictionary and returns the fields defined on that table only, not inherited ones; a table that does not exist returns an empty field list, not an error. Use `SN-Discover-Table-Schema` (Step 3) or `sys_dictionary` when you need every field with its type.

**If using MCP tools:**
```
Tool: SN-Get-Table-Schema
Parameters:
  table_name: incident
```

**If using REST API:**
```bash
GET /api/now/table/sys_dictionary?sysparm_query=name=incident^internal_type!=collection&sysparm_fields=element,column_label,internal_type,max_length,mandatory,reference
```

**Expected Response Fields:**
| Field | Description |
|-------|-------------|
| `element` | Internal field name |
| `column_label` | Display label |
| `internal_type` | Field type (string, reference, integer, etc.) |
| `max_length` | Maximum character length |
| `mandatory` | Whether field is required |
| `reference` | Target table for reference fields |
| `default_value` | Default value if any |
| `choice` | Whether field uses choice list |

### Step 3: Deep Schema Discovery with Relationships

For complex integrations, map the table's fields, references, and parent table.

**If using MCP tools:**
```
Tool: SN-Discover-Table-Schema
Parameters:
  table_name: incident
  include_relationships: true
```

The result covers the fields defined on that table only. `super_class` is the parent table's sys_id: look it up in `sys_db_object` and run the tool again on the parent (`task` for `incident`) to see inherited fields such as `assigned_to`, `priority`, and `state`.

**If using REST API:**
```bash
# Get table hierarchy (parent/child)
GET /api/now/table/sys_db_object?sysparm_query=name=incident&sysparm_fields=name,super_class,label

# Get all reference fields
GET /api/now/table/sys_dictionary?sysparm_query=name=incident^internal_type=reference&sysparm_fields=element,reference

# Get tables that reference this table
GET /api/now/table/sys_dictionary?sysparm_query=reference=incident&sysparm_fields=name,element
```

**Relationship Types to Discover:**
| Relationship | Description | Example |
|--------------|-------------|---------|
| Inheritance | Parent table hierarchy | incident extends task |
| Reference | Foreign key relationship | incident.assigned_to -> sys_user |
| Glide List | Multi-value reference | incident.watch_list -> sys_user (list) |
| Document ID | Dynamic table reference | sys_attachment.table_sys_id |

### Step 4: Understand Field Types

Different field types have different behaviors, storage characteristics, and query syntax.

**Common ServiceNow Field Types:**

| Type Code | Type Name | Description | Query Example |
|-----------|-----------|-------------|---------------|
| `string` | String | Text up to max_length | `short_description=test` |
| `integer` | Integer | Whole numbers | `priority=1` |
| `boolean` | True/False | Boolean values | `active=true` |
| `reference` | Reference | FK to another table | `assigned_to.name=admin` |
| `glide_date` | Date | Date only | `due_date>2024-01-01` |
| `glide_date_time` | Date/Time | Date with time | `sys_created_on>=javascript:gs.daysAgo(7)` |
| `choice` | Choice | Predefined options | `state=1` |
| `journal` | Journal | Append-only text | Cannot query directly |
| `journal_input` | Journal Input | Work notes/comments | `work_notesLIKEupdate` |
| `script` | Script | JavaScript code | N/A |
| `conditions` | Conditions | Encoded query | N/A |

### Step 5: Get Field Documentation

For unfamiliar fields, get detailed documentation including usage examples and best practices.

**If using MCP tools:**
```
Tool: SN-Explain-Field
Parameters:
  table: task
  field: impact
```

Pass the table that defines the field: `impact` is defined on `task`, so asking for `incident.impact` returns "not found".

**If using REST API:**
```bash
# Get field definition
GET /api/now/table/sys_dictionary?sysparm_query=name=task^element=impact&sysparm_fields=element,column_label,internal_type,comments

# Get field documentation
GET /api/now/table/sys_documentation?sysparm_query=name=task^element=impact&sysparm_fields=label,hint,help
```

**The tool returns:** label, type, maximum length, mandatory and read-only flags, and dictionary comments. It does not return choice values; read those from `sys_choice` (Step 6).

### Step 6: Explore Choice Values

For choice fields (dropdowns), discover all valid values and their meanings.

**If using MCP tools:**
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_choice
  query: name=incident^element=state
  fields: value,label,sequence
```

**If using REST API:**
```bash
GET /api/now/table/sys_choice?sysparm_query=name=incident^element=state^ORDERBYsequence&sysparm_fields=value,label,sequence
```

**Common Choice Tables:**
| Table | Purpose |
|-------|---------|
| `sys_choice` | Standard field choices |
| `question_choice` | Catalog variable choices |
| `sys_choice_set` | Reusable choice sets |

### Step 7: Document Findings

Create a schema reference document for your development work.

**Schema Documentation Template:**
```markdown
## Table: incident

### Hierarchy
- Parent: task
- Children: None

### Key Fields
| Field | Type | Required | Reference | Notes |
|-------|------|----------|-----------|-------|
| number | string | auto | - | Auto-generated |
| short_description | string | yes | - | Max 160 chars |
| assigned_to | reference | no | sys_user | Can be empty |
| state | integer | yes | - | Choice: 1-8 |

### State Values
| Value | Label |
|-------|-------|
| 1 | New |
| 2 | In Progress |
| 3 | On Hold |
| 6 | Resolved |
| 7 | Closed |
| 8 | Canceled |

### Key Relationships
- assignment_group -> sys_user_group
- caller_id -> sys_user
- cmdb_ci -> cmdb_ci
- parent_incident -> incident
```

## Tool Usage

### MCP Tools (Claude Code/Desktop)

| Tool | Purpose | When to Use |
|------|---------|-------------|
| `SN-List-Available-Tables` | List tables by category | Starting exploration |
| `SN-Get-Table-Schema` | Table summary or own fields | First look at a table |
| `SN-Discover-Table-Schema` | Fields with types, references | Complex integrations |
| `SN-Explain-Field` | One field's definition | Unfamiliar fields |
| `SN-Query-Table` | Query sys_choice, sys_dictionary | Custom schema queries |

### REST API (ChatGPT/Other)

| Endpoint | Method | Purpose |
|----------|--------|---------|
| `/api/now/table/sys_db_object` | GET | List tables |
| `/api/now/table/sys_dictionary` | GET | Get field definitions |
| `/api/now/table/sys_choice` | GET | Get choice values |
| `/api/now/table/sys_documentation` | GET | Get field documentation |
| `/api/now/table/sys_glide_object` | GET | Get field type definitions |

### Native Tools (Claude Code)

| Tool | Purpose |
|------|---------|
| `Bash` | Execute curl commands for REST API |
| `Read` | Read cached schema files |

## Best Practices

- **Cache Schema Information:** Schema rarely changes - cache results locally to reduce API calls
- **Start with Parent Tables:** Understand task before incident, cmdb_ci before cmdb_ci_computer
- **Check Both sys_dictionary and sys_db_object:** Dictionary has fields, db_object has table metadata
- **Document Reference Chains:** incident -> assignment_group -> sys_user_group helps in dot-walking
- **Verify in Dev First:** Schema may differ between instances due to customizations
- **Use Encoded Query Builder:** Test queries in ServiceNow UI before coding them

## Troubleshooting

### Common Issue 1: Missing Fields in Schema

**Symptom:** Expected field not appearing in schema results
**Cause:** Field may be on parent table, not child table
**Solution:** Run SN-Discover-Table-Schema on the parent table

```
Tool: SN-Discover-Table-Schema
Parameters:
  table_name: task
```

### Common Issue 2: Permission Denied on sys_dictionary

**Symptom:** 403 error when querying sys_dictionary
**Cause:** Missing `personalize_dictionary` or `admin` role
**Solution:** Request appropriate role or use table-specific endpoints

```bash
# Alternative: read one record to see field names with stored and display values
GET /api/now/table/incident?sysparm_limit=1&sysparm_display_value=all
```

### Common Issue 3: Reference Field Shows sys_id Not Value

**Symptom:** Reference fields return sys_id instead of display value
**Cause:** The Table API returns stored values unless asked for display values
**Solution:** Dot-walk to the referenced record's display field (REST calls can also use `sysparm_display_value=true`)

```
Tool: SN-Query-Table
Parameters:
  table_name: incident
  fields: number,assigned_to.name,assignment_group.name
```

### Common Issue 4: Choice Values Not Found

**Symptom:** sys_choice returns empty for a choice field
**Cause:** The choices are defined on a parent table (for example `name=task`), use a choice set, or depend on another field
**Solution:** Query the parent table's name, check sys_choice_set, or query with the dependent value

```
Tool: SN-Query-Table
Parameters:
  table_name: sys_choice
  query: name=incident^element=subcategory^dependent_value=network
```

## Examples

### Example 1: Discover CMDB Computer Schema

```
# Step 1: List CMDB tables
Tool: SN-List-Available-Tables
Parameters:
  category: cmdb

# Result: Lists cmdb_ci, cmdb_ci_computer, cmdb_ci_server, cmdb_rel_ci

# Step 2: Get cmdb_ci_computer's own fields
Tool: SN-Discover-Table-Schema
Parameters:
  table_name: cmdb_ci_computer

# Result includes:
- cpu_core_count (integer)
- cpu_count (integer)
- cpu_speed (decimal)
- disk_space (decimal)
- ram (integer)
- os (string)
- os_version (string)
- serial_number (string)
# Inherited fields (name, ip_address, manufacturer, etc.) are on cmdb_ci and its parents

# Step 3: Understand OS field
Tool: SN-Explain-Field
Parameters:
  table: cmdb_ci_computer
  field: os

# Result: label, type (string), max length, mandatory, read-only, comments
```

### Example 2: Map Incident Reference Relationships

```
# Incident's own reference fields
Tool: SN-Discover-Table-Schema
Parameters:
  table_name: incident
  include_relationships: true

# Result includes: caller_id -> sys_user, resolved_by -> sys_user,
# reopened_by -> sys_user, parent_incident -> incident

# Inherited reference fields: run again on the parent
Tool: SN-Discover-Table-Schema
Parameters:
  table_name: task
  include_relationships: true

# Result includes: assigned_to -> sys_user, assignment_group -> sys_user_group,
# cmdb_ci -> cmdb_ci

# Reverse references (tables that point at incident)
Tool: SN-Query-Table
Parameters:
  table_name: sys_dictionary
  query: reference=incident^ORreference=task^nameNOT LIKEvar__
  fields: name,element,reference
  limit: 100

# Result includes: incident_task.incident -> incident, task_sla.task -> task
```

### Example 3: Catalog Variable Schema Discovery

```
# Step 1: Get catalog variable types
Tool: SN-Query-Table
Parameters:
  table_name: sys_choice
  query: name=question^element=type^language=en
  fields: value,label
  limit: 100

# Result:
- 1: Yes/No
- 2: Multi Line Text
- 3: Multiple Choice
- 4: Numeric Scale
- 5: Select Box
- 6: Single Line Text
- 7: CheckBox
- 8: Reference
- 9: Date
- 10: Date/Time
- etc.

# Step 2: Understand variable definition structure
# item_option_new extends question: run the tool on both
Tool: SN-Discover-Table-Schema
Parameters:
  table_name: question

Tool: SN-Discover-Table-Schema
Parameters:
  table_name: item_option_new

# Result includes:
- name (string): Variable name
- question_text (string): Label shown to user
- type (integer): Variable type from above
- reference (string): For type 8, target table
- cat_item (reference): Parent catalog item
- order (integer): Display sequence
- mandatory (boolean): Required field
```

### Example 4: Custom Application Table Discovery

```
# List custom tables in specific scope
Tool: SN-Query-Table
Parameters:
  table_name: sys_db_object
  query: nameSTARTSWITHx_myapp_
  fields: name,label,super_class

# Result:
- x_myapp_request (label: My App Request, extends: task)
- x_myapp_config (label: Configuration, extends: none)
- x_myapp_log (label: Activity Log, extends: none)

# Get schema for custom table
Tool: SN-Get-Table-Schema
Parameters:
  table_name: x_myapp_request

# Discover custom table relationships
Tool: SN-Discover-Table-Schema
Parameters:
  table_name: x_myapp_request
  include_relationships: true
```

## Related Skills

- `update-set-management` - Managing update sets during development
- `batch-operations` - Creating multiple records using schema knowledge
- `business-rules` - Writing scripts that use discovered fields
- `scripted-rest-apis` - Building integrations based on schema

## References

- [ServiceNow Table Administration](https://docs.servicenow.com/bundle/utah-platform-administration/page/administer/table-administration/concept/c_TableAdministration.html)
- [Dictionary Entries](https://docs.servicenow.com/bundle/utah-platform-administration/page/administer/dictionary/concept/c_Dictionary.html)
- [Field Types Reference](https://docs.servicenow.com/bundle/utah-platform-administration/page/administer/field-administration/reference/r_FieldTypes.html)
- [Table Hierarchy and Inheritance](https://docs.servicenow.com/bundle/utah-platform-administration/page/administer/table-administration/concept/table-extension.html)
