---
name: automated-testing
version: 1.2.1
description: "Use when creating, changing, running or debugging ServiceNow Automated Test Framework (ATF) tests, suites and steps, or reading their results and logs."
author: Happy Technologies LLC
tags: [development, testing, atf, automation, quality, tdd, ci-cd]
platforms: [claude-code, claude-desktop, chatgpt, cursor, any]
tools:
  mcp:
    - SN-Create-Record
    - SN-Query-Table
    - SN-Update-Record
    - SN-Execute-Background-Script
    - SN-Aggregate
    - SN-Run-ATF-Test
    - SN-Run-ATF-Suite
    - SN-Get-CICD-Progress
    - SN-Get-ATF-Results
    - SN-Get-ATF-Test-Logs
    - SN-Bulk-Delete
  rest:
    - /api/now/table/sys_atf_test
    - /api/now/table/sys_atf_test_suite
    - /api/now/table/sys_atf_step
    - /api/now/table/sys_atf_test_result
    - /api/now/table/sys_atf_step_config
    - /api/sn_cicd/tests/run_test
    - /api/sn_cicd/testsuite/run
    - /api/sn_cicd/progress/{progress_id}
    - /api/sn_cicd/tests/test/results/{result_id}
    - /api/sn_cicd/tests/test/results/{result_id}/logs
    - /api/sn_cicd/testsuite/results/{result_id}
  native:
    - Bash
    - Read
complexity: advanced
estimated_time: 30-60 minutes
---

# Automated Test Framework (ATF)

## Overview

The Automated Test Framework (ATF) is ServiceNow's native testing solution for validating platform functionality. This skill covers:

- Creating test suites and organizing tests
- Building tests with various step types (Server, Client, UI)
- Writing assertions and validations
- Managing test data setup and cleanup
- Implementing parameterized tests
- Running tests and suites with the ATF tools (CI/CD REST API) and reading results and logs
- Analyzing test results and failures
- Integrating ATF with CI/CD pipelines
- Best practices for maintainable, reliable tests

**When to use:** Before deploying changes to production, during development (TDD), after upgrades, and as part of regression testing.

**Who should use this:** Developers, QA engineers, and administrators who need to ensure platform reliability.

## Prerequisites

- **Roles:** `atf_test_admin` (full access) or `atf_test_designer` (create/edit tests)
- **Plugins:** Automated Test Framework (com.snc.automated_testing); CI/CD REST API (`com.glide.continuousdelivery`) to run tests with the ATF tools
- **Running tests:** `sn_cicd.sys_ci_automation` or `admin` role for the MCP user, and `sn_atf.runner.enabled` = `true` (see Step 7.1)
- **Access:** sys_atf_test, sys_atf_test_suite, sys_atf_step tables
- **Server:** Happy Platform MCP 7.3.1 or later for `SN-Aggregate` and `SN-Bulk-Delete`. If a tool is not listed, say
  so; do not replace it with a background script without approval.
- **Knowledge:** Basic understanding of ServiceNow scripting (GlideRecord, client scripts)
- **Related Skills:** `script-execution`, `update-set-management`

## ATF Architecture

```
┌─────────────────────────────────────────────────────────────┐
│                      Test Suite                              │
│  (Groups related tests, runs in sequence or parallel)        │
├─────────────────────────────────────────────────────────────┤
│  ┌─────────────┐  ┌─────────────┐  ┌─────────────┐          │
│  │   Test 1    │  │   Test 2    │  │   Test 3    │          │
│  │ (Scenario)  │  │ (Scenario)  │  │ (Scenario)  │          │
│  └──────┬──────┘  └──────┬──────┘  └──────┬──────┘          │
│         │                │                │                  │
│  ┌──────▼──────┐  ┌──────▼──────┐  ┌──────▼──────┐          │
│  │   Steps     │  │   Steps     │  │   Steps     │          │
│  │ 1. Setup    │  │ 1. Setup    │  │ 1. Setup    │          │
│  │ 2. Action   │  │ 2. Action   │  │ 2. Action   │          │
│  │ 3. Assert   │  │ 3. Assert   │  │ 3. Assert   │          │
│  │ 4. Cleanup  │  │ 4. Cleanup  │  │ 4. Cleanup  │          │
│  └─────────────┘  └─────────────┘  └─────────────┘          │
└─────────────────────────────────────────────────────────────┘
```

## Key Tables

| Table | Purpose |
|-------|---------|
| `sys_atf_test_suite` | Test suite containers |
| `sys_atf_test` | Individual test definitions |
| `sys_atf_step` | Test steps within tests |
| `sys_atf_step_config` | Step type configurations |
| `sys_atf_test_result` | Test execution results |
| `sys_atf_test_result_item` | Individual step results |
| `sys_atf_parameter_variable` | Parameter definitions (parameterized tests) |
| `sys_atf_parameter_set` | Test run data sets (parameterized tests) |
| `atf_input_variable` / `atf_output_variable` | Input and output definitions of a step configuration |
| `sys_atf_test_suite_test` | Suite-to-test relationships |

## Procedure

### Phase 1: Create Test Suite

#### Step 1.1: Create the Test Suite

Organize related tests into a suite for easier management and execution.

**Using MCP:**
```
Tool: SN-Create-Record
Parameters:
  table_name: sys_atf_test_suite
  data:
    name: "Incident Management Tests"
    description: "Comprehensive tests for incident creation, assignment, resolution, and closure workflows"
    active: true
```

**Using REST API:**
```bash
POST /api/now/table/sys_atf_test_suite
Content-Type: application/json

{
  "name": "Incident Management Tests",
  "description": "Comprehensive tests for incident creation, assignment, resolution, and closure workflows",
  "active": "true"
}
```

#### Step 1.2: Query Existing Test Suites

**Using MCP:**
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_atf_test_suite
  query: active=true
  fields: sys_id,name,description,parent,sys_updated_on
  limit: 50
```

### Phase 2: Create Tests

#### Step 2.1: Create a Basic Test

Each test represents a specific scenario to validate.

**Using MCP:**
```
Tool: SN-Create-Record
Parameters:
  table_name: sys_atf_test
  data:
    name: "Create P1 Incident and Verify Auto-Assignment"
    description: "Tests that P1 incidents are automatically assigned to the Critical Incidents team"
    active: true
```

#### Step 2.2: Add Test to Suite

Link the test to your test suite.

**Using MCP:**
```
Tool: SN-Create-Record
Parameters:
  table_name: sys_atf_test_suite_test
  data:
    test_suite: [suite_sys_id]
    test: [test_sys_id]
    order: 100  # Execution order (100, 200, 300...)
```

### Phase 3: Create Test Steps

A step is a `sys_atf_step` record that points at a step configuration (`sys_atf_step_config`). Its inputs are
not columns: `SN-Create-Record` silently ignores an `inputs` object. Create the step first, then set the inputs
with a background script (needs `admin`) or on the test form.

#### Step 3.1: Create the Step

Look up the step configuration by name:
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_atf_step_config
  query: name=Record Insert^active=true
  fields: sys_id,name
```

```
Tool: SN-Create-Record
Parameters:
  table_name: sys_atf_step
  data:
    test: [test_sys_id]
    step_config: [step_config_sys_id]
    order: 1
```

#### Step 3.2: Set the Inputs

```
Tool: SN-Execute-Background-Script
Parameters:
  script: |
    var step = new GlideRecord('sys_atf_step');
    if (step.get('[step_sys_id]')) {
        step.inputs.table = 'incident';
        step.inputs.field_values = 'short_description=ATF test - server outage^impact=1^urgency=1^EQ';
        step.update();
        gs.info(step.inputs.table + ' | ' + step.inputs.field_values);
    }
  description: Set ATF step inputs
```

`field_values` and `conditions` are encoded queries.

#### Step 3.3: Common Step Configurations

| Step configuration | Inputs | Outputs |
|--------------------|--------|---------|
| Record Insert | `table`, `field_values`, `assert_type`, `enforce_security` | `table`, `record_id` |
| Record Query | `table`, `field_values`, `assert_type`, `enforce_security` | `table`, `first_record` |
| Record Update | `table`, `record_id`, `field_values`, `assert_type`, `enforce_security` | |
| Record Validation | `table`, `record_id`, `field_values`, `assert_type`, `enforce_security` | |
| Record Delete | `table`, `record_id`, `assert_type`, `enforce_security` | |
| Impersonate | `user` | `user` |
| Run Server Side Script | `script` | `table`, `record_id` |
| Open a New Form | `table`, `view` | |
| Open an Existing Record | `table`, `record_id`, `view` | |
| Set Field Values | `table`, `field_values` | |
| Field Values Validation | `table`, `conditions` | |
| Field State Validation | `table`, `visible`, `not_visible`, `read_only`, `not_read_only`, `mandatory`, `not_mandatory` | |
| Click a UI Action | `table`, `ui_action`, `action_type`, `assert_type` | `table`, `record_id` |

Form steps run in a browser (client test runner). The others run on the server.

#### Step 3.4: Pass Data Between Steps

- In an input: `{{step['<step_sys_id>'].record_id}}`
- In a server-side script: `steps('<step_sys_id>').record_id`

```
step.inputs.record_id = "{{step['<insert_step_sys_id>'].record_id}}";
```

### Phase 4: Assertions and Validations

#### Step 4.1: Built-in Assertions

| To assert | Step configuration | Inputs |
|-----------|--------------------|--------|
| Field values on a record | Record Validation | `record_id`, `field_values`, `assert_type=record_validated` |
| A matching record exists | Record Query | `field_values`, `assert_type=records_match_query` |
| No matching record exists | Record Query | `field_values`, `assert_type=no_records_match_query` |
| A write is blocked | Record Insert/Update/Delete | `assert_type=record_not_inserted` / `record_not_updated` / `record_not_deleted`, `enforce_security` on |
| Field values on a form | Field Values Validation | `conditions` |

#### Step 4.2: Custom Script Assertions

For other checks, use a Run Server Side Script step. Return `true` to pass and `false` to fail; keep the
function wrapper that the step's default script provides:

```javascript
(function(outputs, steps, params, stepResult, assertEqual) {
    var gr = new GlideRecord('incident');
    if (!gr.get(steps('<insert_step_sys_id>').record_id)) {
        stepResult.setOutputMessage('Incident not found');
        return false;
    }

    assertEqual({ name: 'state is New', shouldbe: '1', value: gr.getValue('state') });

    var sla = new GlideRecord('task_sla');
    sla.addQuery('task', gr.getUniqueValue());
    sla.query();
    if (!sla.hasNext()) {
        stepResult.setOutputMessage('No SLA attached to the P1 incident');
        return false;
    }
    return true;
})(outputs, steps, params, stepResult, assertEqual);
```

### Phase 5: Test Data Management

#### Step 5.1: Setup Test Data

Create the data a test needs in its first steps: Record Insert or Create a User steps, or a Run Server Side
Script step:

```javascript
(function(outputs, steps, params, stepResult, assertEqual) {
    var group = new GlideRecord('sys_user_group');
    group.initialize();
    group.setValue('name', 'ATF Test Group ' + gs.generateGUID().substring(0, 8));
    outputs.table = 'sys_user_group';
    outputs.record_id = group.insert();
    return !!outputs.record_id;
})(outputs, steps, params, stepResult, assertEqual);
```

#### Step 5.2: Cleanup

No cleanup step is needed: ATF tracks the records a test creates or changes and rolls them back when the test
ends. Some tables are excluded from rollback (for example `sys_email`, `ecc_queue`, `syslog*`, `ts_*`, `v_*`);
remove only what a test wrote there yourself.

### Phase 6: Parameterized Tests

A parameterized test runs once per data set. Enable it on the test:

```
Tool: SN-Update-Record
Parameters:
  table_name: sys_atf_test
  sys_id: [test_sys_id]
  data:
    enable_parameterized_testing: true
```

Then, on the test form, add parameters (Parameter Definitions related list) and data sets (Test Run Data
Sets), and pick a parameter for a step input with the picker next to the field. A parameterized test fails if
it has no data set, and it cannot contain a Run Server Side Script step.

### Phase 7: Running Tests

Run tests with the ATF tools (happy-platform-mcp 7.x), which call the CI/CD REST API (`/api/sn_cicd`). Do not start runs from background or scheduled scripts. `SN-Run-ATF-Test` and `SN-Run-ATF-Suite` execute tests on the instance (tests can create, change, or roll back data); the other three tools only read.

#### Step 7.1: Preflight

1. The CI/CD REST API plugin is active:
```
Tool: SN-Query-Table
Parameters:
  table_name: v_plugin
  query: id=com.glide.continuousdelivery
  fields: id,name,active
```
The plugin is active when the row exists and `active` is the string `"active"` (not a boolean).

2. The MCP user has `sn_cicd.sys_ci_automation` or `admin`:
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_user_has_role
  query: user.user_name=[mcp_user]^role.name=sn_cicd.sys_ci_automation^ORrole.name=admin
  fields: role.name
```

3. ATF execution is enabled. `sn_atf.runner.enabled` is `false` by default on PDIs, and runs then fail with `ATF_RUNNER_DISABLED`:
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_properties
  query: name=sn_atf.runner.enabled
  fields: sys_id,name,value
```
If it is `false`, setting it to `true` is a configuration change: get approval, record the original value, set it with `SN-Update-Record`, and restore the original value when testing ends. Do not enable it on production instances.

UI steps also need an open Client Test Runner or `run_in_cloud: true`.

#### Step 7.2: Run a Test or Suite

**Run one test:**
```
Tool: SN-Run-ATF-Test
Parameters:
  test_sys_id: [test_sys_id]   # or test_name (must match exactly one test)
  capture_node_logs: true      # required for SN-Get-ATF-Test-Logs later
  wait: true                   # default; polls until finished or timeout_seconds
  timeout_seconds: 45          # default 45, max 600
```

**Run a suite:**
```
Tool: SN-Run-ATF-Suite
Parameters:
  test_suite_sys_id: [suite_sys_id]   # or test_suite_name
  browser_name: chrome                # optional, for UI steps
  wait: true
  timeout_seconds: 120
```

`status` is `successful`, `failed`, `canceled`, `timeout`, `unknown`, or `started` (with `wait: false`). Suite results carry `counts` (passed, failed, errored, skipped) and `tests`, one row per test with `test_name`, `status`, `output`, and a `link` to its `sys_atf_test_result` record (capped at 200 rows; `tests_truncated` marks more).

#### Step 7.3: Continue a Run That Timed Out

`status: "timeout"` is not a failure: the run keeps going on the instance. Never start it again; continue with the returned `progress_id`:
```
Tool: SN-Get-CICD-Progress
Parameters:
  progress_id: [progress_id]
  wait: true
  timeout_seconds: 120
```
Repeat while `timed_out: true`. When `finished` is true, pass `results.id` to Step 7.4. Handle `status: "unknown"` (run started, progress unreadable) the same way.

#### Step 7.4: Read Results

```
Tool: SN-Get-ATF-Results
Parameters:
  result_id: [results.id]
  result_type: suite   # or test
```
For a suite, read each test's outcome from `tests`; the `sys_id` in a failing row's `link` is its test result, used for logs (Step 7.5) and step results (Step 8.2).

#### Step 7.5: Read Test Logs

Logs exist only when the run used `capture_node_logs: true` (an `SN-Run-ATF-Test` option); otherwise the tool returns `logs: []` with a note.
```
Tool: SN-Get-ATF-Test-Logs
Parameters:
  result_id: [test_result_sys_id]
  pattern: error|fail   # optional regex, matched case-insensitively
  limit: 100
```

#### Step 7.6: Run Errors

| Error code | Cause | Fix |
|------------|-------|-----|
| `CICD_PLUGIN_INACTIVE` | `/api/sn_cicd` missing (HTTP 400/404 or a non-JSON page) | Activate "CI/CD REST API" (`com.glide.continuousdelivery`) under System Definition > Plugins, with approval |
| `CICD_ROLE_MISSING` | HTTP 403 | Grant `sn_cicd.sys_ci_automation` (or `admin`) to the MCP user |
| `ATF_RUNNER_DISABLED` | HTTP 400 "Start ATF test Failed with the given test ID" | Set `sn_atf.runner.enabled` to `true` (Step 7.1) and restore it afterwards; if already `true`, check that the test or suite id exists and is active |
| `CICD_UNAUTHORIZED` | HTTP 401 | Fix the instance credentials the MCP server uses |

#### Step 7.7: Scheduled and Role-Based Runs

- **Recurring runs:** use ATF's built-in suite scheduling or a CI pipeline (Phase 9), not a scheduled script.
- **Run as another user:** runs execute as the MCP user; add an Impersonate step inside the test (see Example 2).

### Phase 8: Test Results Analysis

#### Step 8.1: Query Test Results

For one run, use `SN-Get-ATF-Results` (Step 7.4). For history:

**Get Latest Test Results:**
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_atf_test_result
  query: test=[test_sys_id]^ORDERBYDESCsys_created_on
  fields: sys_id,status,start_time,end_time,run_time,output
  limit: 10
```

**Get Suite Execution Results:**
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_atf_test_suite_result
  query: test_suite=[suite_sys_id]^ORDERBYDESCsys_created_on
  fields: sys_id,status,start_time,end_time,success_count,failure_count,error_count,skip_count
  limit: 5
```

#### Step 8.2: Analyze Failed Steps

**Get Step-Level Results for Failed Test:**
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_atf_test_result_item
  query: test_result=[test_result_sys_id]^status=failure
  fields: sys_id,step,status,summary,output
  limit: 50
```

#### Step 8.3: Aggregate Test Metrics

**Using MCP:**
```
Tool: SN-Aggregate
Parameters:
  table_name: sys_atf_test_result
  query: sys_created_on>=javascript:gs.daysAgoStart(7)
  group_by: status
```

Status values include `success`, `success_with_warnings`, `failure`, `error`, `skipped` and `canceled`.

### Phase 9: CI/CD Integration

#### Step 9.1: REST API for CI/CD

The ATF tools wrap these CI/CD REST API endpoints, which pipelines can call directly. Run parameters go in the query string.

| Endpoint | Returns |
|----------|---------|
| `POST /api/sn_cicd/testsuite/run?test_suite_sys_id=[suite_sys_id]` (or `test_suite_name`) | `result.links.progress.id` |
| `POST /api/sn_cicd/tests/run_test?test_sys_id=[test_sys_id]` | `result.links.progress.id` |
| `GET /api/sn_cicd/progress/[progress_id]` | `result.status` (`0` pending, `1` running, `2` successful, `3` failed, `4` canceled) and `result.links.results.id` |
| `GET /api/sn_cicd/testsuite/results/[result_id]` | `test_suite_status`, `rolledup_test_success_count`, `rolledup_test_failure_count`, `rolledup_test_error_count`, `rolledup_test_skip_count` |
| `GET /api/sn_cicd/tests/test/results/[result_id]` | `test_status`, `output` |
| `GET /api/sn_cicd/tests/test/results/[result_id]/logs?sysparm_regex=error` | Logs captured by a run with `capture_node_logs` |

**Using now-sdk:** `now-sdk cicd` wraps the same API:
```bash
now-sdk cicd testsuite run --test-suite-name "My Test Suite"
now-sdk cicd test run --test-name "My Test"
now-sdk cicd test logs --result-id <result_id> --pattern 'error|fail'
```

#### Step 9.2: Integration with Jenkins

**Jenkins Pipeline Example:**
```groovy
pipeline {
  agent any

  environment {
    SN_INSTANCE = 'https://dev123.service-now.com'
    SN_CREDENTIALS = credentials('servicenow-api')
  }

  stages {
    stage('Run ATF Tests') {
      steps {
        script {
          // Start test suite
          def response = httpRequest(
            url: "${SN_INSTANCE}/api/sn_cicd/testsuite/run?test_suite_sys_id=${params.TEST_SUITE_ID}",
            httpMode: 'POST',
            authentication: 'servicenow-api'
          )

          def run = readJSON text: response.content
          env.PROGRESS_ID = run.result.links.progress.id
        }
      }
    }

    stage('Wait for Results') {
      steps {
        script {
          def progress
          timeout(time: 30, unit: 'MINUTES') {
            while (true) {
              sleep 30
              def response = httpRequest(
                url: "${SN_INSTANCE}/api/sn_cicd/progress/${env.PROGRESS_ID}",
                authentication: 'servicenow-api'
              )
              progress = readJSON(text: response.content).result
              if (!(progress.status.toString() in ['0', '1'])) break  // 0 pending, 1 running
            }
          }
          env.PROGRESS_STATUS = progress.status.toString()
          env.RESULT_ID = progress.links?.results?.id ?: ''
        }
      }
    }

    stage('Evaluate Results') {
      steps {
        script {
          if (!env.RESULT_ID) {
            error "ATF run ended without results (progress status ${env.PROGRESS_STATUS})"
          }
          def response = httpRequest(
            url: "${SN_INSTANCE}/api/sn_cicd/testsuite/results/${env.RESULT_ID}",
            authentication: 'servicenow-api'
          )
          def results = readJSON(text: response.content).result

          if (env.PROGRESS_STATUS != '2' || "${results.rolledup_test_failure_count}" != '0' || "${results.rolledup_test_error_count}" != '0') {
            error "ATF tests failed: ${results.rolledup_test_failure_count} failed, ${results.rolledup_test_error_count} errored"
          }
        }
      }
    }
  }
}
```

#### Step 9.3: Integration with GitHub Actions

**GitHub Actions Workflow:**
```yaml
name: ServiceNow ATF Tests

on:
  push:
    branches: [main]
  pull_request:
    branches: [main]

jobs:
  atf-tests:
    runs-on: ubuntu-latest

    steps:
      - name: Run ATF Test Suite
        id: run-tests
        run: |
          RESPONSE=$(curl -s -X POST \
            -u "${{ secrets.SN_USERNAME }}:${{ secrets.SN_PASSWORD }}" \
            "${{ vars.SN_INSTANCE }}/api/sn_cicd/testsuite/run?test_suite_sys_id=${{ vars.ATF_SUITE_ID }}")

          PROGRESS_ID=$(echo "$RESPONSE" | jq -r '.result.links.progress.id')
          echo "progress_id=$PROGRESS_ID" >> $GITHUB_OUTPUT

      - name: Wait for Completion
        id: wait
        timeout-minutes: 30
        run: |
          STATUS=0
          while [ "$STATUS" = "0" ] || [ "$STATUS" = "1" ]; do  # 0 pending, 1 running
            sleep 30
            RESPONSE=$(curl -s \
              -u "${{ secrets.SN_USERNAME }}:${{ secrets.SN_PASSWORD }}" \
              "${{ vars.SN_INSTANCE }}/api/sn_cicd/progress/${{ steps.run-tests.outputs.progress_id }}")
            STATUS=$(echo "$RESPONSE" | jq -r '.result.status')
            echo "Progress: $(echo "$RESPONSE" | jq -r '.result.status_label')"
          done
          echo "status=$STATUS" >> $GITHUB_OUTPUT
          echo "result_id=$(echo "$RESPONSE" | jq -r '.result.links.results.id // empty')" >> $GITHUB_OUTPUT

      - name: Get Results
        run: |
          RESPONSE=$(curl -s \
            -u "${{ secrets.SN_USERNAME }}:${{ secrets.SN_PASSWORD }}" \
            "${{ vars.SN_INSTANCE }}/api/sn_cicd/testsuite/results/${{ steps.wait.outputs.result_id }}")

          # Gate on progress status and roll-up counts; a failed suite reports test_suite_status "failure".
          PASS=$(echo "$RESPONSE" | jq -r '.result.rolledup_test_success_count')
          FAIL=$(echo "$RESPONSE" | jq -r '.result.rolledup_test_failure_count')
          ERRORED=$(echo "$RESPONSE" | jq -r '.result.rolledup_test_error_count')

          echo "Results: $PASS passed, $FAIL failed, $ERRORED errored"

          if [ "${{ steps.wait.outputs.status }}" != "2" ] || [ "$FAIL" != "0" ] || [ "$ERRORED" != "0" ]; then
            echo "::error::ATF tests failed"
            exit 1
          fi
```

### Phase 10: Advanced Patterns

#### Step 10.1: Reusable Step Configurations

Before writing a script step, check whether a step configuration already does the job.

**Query Available Step Configs:**
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_atf_step_config
  query: active=true^ORDERBYname
  fields: sys_id,name,category
  limit: 200
```

A configuration's inputs and outputs are the `atf_input_variable` and `atf_output_variable` records whose
`model_id` is its sys_id.

#### Step 10.2: Test Data Factory Pattern

Create a script include for generating test data.

**Using MCP:**
```
Tool: SN-Create-Record
Parameters:
  table_name: sys_script_include
  data:
    name: ATFTestDataFactory
    api_name: global.ATFTestDataFactory
    active: true
    client_callable: false
    description: "Factory for creating consistent ATF test data"
    script: |
      var ATFTestDataFactory = Class.create();
      ATFTestDataFactory.prototype = {

        initialize: function() {
          this.createdRecords = [];
        },

        createTestIncident: function(options) {
          options = options || {};

          var gr = new GlideRecord('incident');
          gr.initialize();
          gr.short_description = options.short_description ||
            'ATF Test Incident ' + gs.generateGUID().substring(0, 8);
          gr.description = options.description || 'Created by ATF Test';
          gr.impact = options.impact || 3;   // priority is calculated from impact and urgency
          gr.urgency = options.urgency || 3;
          gr.category = options.category || 'software';
          gr.caller_id = options.caller_id || gs.getUserID();

          var sysId = gr.insert();
          this.createdRecords.push({ table: 'incident', sys_id: sysId });

          return sysId;
        },

        createTestUser: function(options) {
          options = options || {};
          var username = 'atf_' + gs.generateGUID().substring(0, 8);

          var gr = new GlideRecord('sys_user');
          gr.initialize();
          gr.user_name = options.user_name || username;
          gr.first_name = options.first_name || 'ATF';
          gr.last_name = options.last_name || 'User';
          gr.email = options.email || username + '@test.example.com';
          gr.active = true;

          var sysId = gr.insert();
          this.createdRecords.push({ table: 'sys_user', sys_id: sysId });

          return sysId;
        },

        createTestGroup: function(options) {
          options = options || {};

          var gr = new GlideRecord('sys_user_group');
          gr.initialize();
          gr.name = options.name || 'ATF Group ' + gs.generateGUID().substring(0, 8);
          gr.active = true;

          var sysId = gr.insert();
          this.createdRecords.push({ table: 'sys_user_group', sys_id: sysId });

          return sysId;
        },

        cleanup: function() {
          // Delete in reverse order to handle dependencies
          for (var i = this.createdRecords.length - 1; i >= 0; i--) {
            var record = this.createdRecords[i];
            var gr = new GlideRecord(record.table);
            if (gr.get(record.sys_id)) {
              gr.deleteRecord();
            }
          }
          this.createdRecords = [];
        },

        type: 'ATFTestDataFactory'
      };
```

**Using Factory in Test** (script of a Run Server Side Script step):
```javascript
(function(outputs, steps, params, stepResult, assertEqual) {
    var factory = new ATFTestDataFactory();
    outputs.table = 'incident';
    outputs.record_id = factory.createTestIncident({
        impact: 1,
        urgency: 1,
        short_description: 'Critical Server Issue'
    });
    return !!outputs.record_id;
})(outputs, steps, params, stepResult, assertEqual);
```

#### Step 10.3: Preconditions

A step cannot mark its own test as skipped. Check prerequisites in the first step and fail with a clear
message:

```javascript
(function(outputs, steps, params, stepResult, assertEqual) {
    if (!GlidePluginManager.isActive('com.snc.change_management')) {
        stepResult.setOutputMessage('Prerequisite not met: Change Management plugin not active');
        return false;
    }
    return true;
})(outputs, steps, params, stepResult, assertEqual);
```

## Tool Usage Summary

| Operation | MCP Tool | Purpose |
|-----------|----------|---------|
| Create Test Suite | SN-Create-Record | Create sys_atf_test_suite |
| Create Test | SN-Create-Record | Create sys_atf_test |
| Create Step | SN-Create-Record | Create sys_atf_step |
| Set Step Inputs | SN-Execute-Background-Script | Write `step.inputs.*` |
| Aggregate Results | SN-Aggregate | Count results by status |
| Query Results | SN-Query-Table | Read sys_atf_test_result history |
| Run Test | SN-Run-ATF-Test | Execute one test via sn_cicd |
| Run Suite | SN-Run-ATF-Suite | Execute a suite via sn_cicd |
| Continue Run | SN-Get-CICD-Progress | Wait on a run that timed out |
| Read Result | SN-Get-ATF-Results | Test or suite outcome, per-test rows |
| Read Logs | SN-Get-ATF-Test-Logs | Logs of a run with capture_node_logs |
| Get Step Configs | SN-Query-Table | List sys_atf_step_config |
| Update Test | SN-Update-Record | Modify test properties |

## Best Practices

### Test Design
- **Single Responsibility:** Each test should validate one specific scenario
- **Independence:** Tests should not depend on other tests' execution order
- **Isolation:** Use unique test data to prevent conflicts with other tests
- **Cleanup:** Rely on ATF rollback; write cleanup only for tables excluded from rollback
- **Naming:** Use descriptive names: `[Feature]_[Scenario]_[ExpectedResult]`

### Test Data
- **Generate Unique Data:** Use GUIDs or timestamps in test data names
- **Avoid Production Data:** Never reference real user data in tests
- **Minimal Data:** Create only the data needed for the test
- **Data Factory Pattern:** Use script includes for consistent data creation

### Assertions
- **Specific Assertions:** Assert specific values, not just "not empty"
- **Multiple Checks:** Validate all critical aspects of the outcome
- **Meaningful Messages:** Include context in assertion failure messages
- **Negative Testing:** Test that invalid operations are correctly rejected

### Performance
- **Limit Queries:** Use setLimit() and efficient queries
- **Batch Operations:** Group similar operations together
- **Avoid UI Tests When Possible:** Server-side tests are faster and more reliable
- **Parallel Suites:** Run independent test suites in parallel

### Maintenance
- **Version Control:** Include tests in update sets
- **Documentation:** Add descriptions to tests and steps
- **Refactoring:** Update tests when requirements change
- **Regular Execution:** Run tests frequently to catch issues early

## Troubleshooting

### Test Fails to Start

**Symptom:** A run tool returns `ATF_RUNNER_DISABLED`, or the run stays `pending` until `timeout`
**Causes:**
- `sn_atf.runner.enabled` is `false` (the PDI default)
- UI steps with no open Client Test Runner and no `run_in_cloud: true`
**Solution:** Run the Step 7.1 preflight. For UI steps, open a Client Test Runner or set `run_in_cloud: true`. Continue a pending run with `SN-Get-CICD-Progress`; do not start it again.

### UI Tests Fail Randomly

**Symptom:** Same UI test passes and fails intermittently
**Causes:**
- Timing issues with page load
- DOM changes between runs
- Browser version differences
**Solution:**
- Use stable element selectors
- Specify browser version in test configuration

### Step Variables Not Resolved

**Symptom:** A value from an earlier step is empty or appears literally
**Causes:**
- Wrong syntax: inputs use `{{step['<step_sys_id>'].record_id}}`, scripts use `steps('<step_sys_id>').record_id`
- The referenced step runs later, or does not declare that output
**Solution:** check the step order and what each input holds:
```
Tool: SN-Query-Table
Parameters:
  table_name: sys_variable_value
  query: document=sys_atf_step^document_key=[step_sys_id]
  fields: variable.element,value
```

### Test Data Left Behind

**Symptom:** Test data accumulates in the instance
**Causes:**
- The test wrote to a table that is excluded from rollback
- Data was created outside ATF (manual runs of a factory, background scripts)
**Solution:** list the leftovers with `SN-Query-Table` on the one table concerned, using a marker your tests put
in a field that exists on it, and remove them with `SN-Bulk-Delete` (dry run first). Never filter on a field the
table lacks: the condition is dropped and every record matches.

### CI/CD Pipeline Timeout

**Symptom:** Pipeline fails waiting for test completion
**Causes:**
- Test suite takes too long
- ServiceNow instance performance issues
- Network connectivity problems
**Solution:**
- Bound the wait (Jenkins `timeout`, Actions `timeout-minutes`); a timed-out wait does not stop the run, so check its progress before starting another
- Split large suites into smaller ones
- Use parallel test execution

## Examples

Each step below is one `SN-Create-Record` on `sys_atf_step` (Step 3.1) followed by setting its inputs
(Step 3.2). `{insert}` stands for `{{step['<sys_id of step 100>'].record_id}}`. ATF rolls the data back.

### Example 1: Complete Incident Lifecycle Test

```
Tool: SN-Create-Record
Parameters:
  table_name: sys_atf_test
  data:
    name: "Incident_Lifecycle_NewToResolved"
    description: "Validates the incident workflow from creation to resolution"
    active: true
```

| Order | Step configuration | Inputs |
|-------|--------------------|--------|
| 100 | Record Insert | `table=incident`, `field_values=short_description=ATF lifecycle test^category=software^EQ` |
| 200 | Record Validation | `table=incident`, `record_id={insert}`, `field_values=state=1^EQ` |
| 300 | Record Update | `table=incident`, `record_id={insert}`, `field_values=state=2^assigned_to=[user_sys_id]^EQ` |
| 400 | Record Update | `table=incident`, `record_id={insert}`, `field_values=state=6^close_code=Solution provided^close_notes=ATF test^EQ` |
| 500 | Record Validation | `table=incident`, `record_id={insert}`, `field_values=state=6^resolved_atISNOTEMPTY^EQ` |

### Example 2: Role-Based Access Test

ITIL users can update incidents but not delete them. GlideRecord in a script step does not enforce ACLs, so
use record steps with `enforce_security` on.

| Order | Step configuration | Inputs |
|-------|--------------------|--------|
| 100 | Record Insert | `table=incident`, `field_values=short_description=ATF access test^EQ` |
| 200 | Impersonate | `user=[itil_user_sys_id]` |
| 300 | Record Update | `table=incident`, `record_id={insert}`, `field_values=work_notes=ITIL update test^EQ`, `enforce_security=true` |
| 400 | Record Delete | `table=incident`, `record_id={insert}`, `assert_type=record_not_deleted`, `enforce_security=true` |

## Related Skills

- `script-execution` - Background script patterns for ATF
- `update-set-management` - Version control for tests
- `deployment-workflow` - Deploy tests between instances
- `acl-management` - Test ACL configurations
- `fluent-sdk` - Define ATF tests in code; now-sdk 4.14 Fluent adds reusable tests (`isReusable`, `atf.executeTest`)

## References

- [ATF Documentation](https://docs.servicenow.com/bundle/utah-application-development/page/administer/auto-test-framework/concept/automated-test-framework.html)
- [ATF API Reference](https://developer.servicenow.com/dev.do#!/reference/api/utah/server/sn_atf-namespace)
- [CI/CD Integration](https://docs.servicenow.com/bundle/utah-application-development/page/build/cicd-api/concept/c_CICDIntegration.html)
- [Test Design Best Practices](https://developer.servicenow.com/dev.do#!/learn/learning-plans/utah/new_to_servicenow/app_store_learnv2_atf_utah_automated_test_framework)
