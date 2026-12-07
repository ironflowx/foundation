Feature: Forking a run

  Background:
    Given a fresh engine
    And function "charge" with code "v1", no trigger and no policy
    And an executor with scope "execute"
    And an operator with scopes "read" and "write"

  # ---- Fork ----

  @FRK-001 @release-0.5
  Scenario: A fork is a new run, and its source is as it was
    Given a run of "charge" was started with input {"order": 7}
    And an execution completed step 1 "reserve", failed step 2 "pay" for good, and failed the run naming step 2
    When the operator forks the run from step 2
    Then the answer is a new run ID, not a duplicate
    And the fork reads as queued, due at once, with input {"order": 7}, code "v1", 1 step, execution 0, created by the operator
    And its forked_from is the source and step 2
    And the source is as it was, but for one journal entry more

  @FRK-002 @release-0.5
  Scenario: A fork answers its carried steps with their recorded outcomes
    Given the source of FRK-001, whose step 1 "reserve" was completed with output {"id":  9007199254740993}
    And the operator forked it from step 2
    When an execution of the fork begins step 1 "reserve"
    Then the engine answers completed, with {"id":  9007199254740993} byte for byte, and nothing is appended
    When it begins step 2 "pay"
    Then the engine answers run, with attempt 1

  @FRK-003 @release-0.5
  Scenario: A carried failure answers failed
    Given an execution failed step 1 "lookup" for good with code "missing", completed step 2 "fallback" and completed the run
    And the operator forked that run from step 3
    When an execution of the fork begins step 1 "lookup"
    Then the engine answers failed, with code "missing"
    When it begins step 2 "fallback"
    Then the engine answers completed

  @FRK-004 @release-0.5
  Scenario: A fork from step 1 runs the function again from the start
    Given the source of FRK-001
    When the operator forks it from step 1
    Then the fork has 0 steps
    And an execution of the fork that begins step 1 "reserve" is answered run

  @FRK-005 @release-0.5
  Scenario Outline: A fork past the source's recorded steps is refused
    Given the source of FRK-001, with step 1 recorded and step 2 failed for good
    When the operator forks it from step <n>
    Then the fork is refused as invalid, with the reason <reason><hint>
    And no run was created

    Examples:
      | n    | reason                 | hint                            |
      | 0    | from_step_out_of_range |                                 |
      | 4    | steps_not_recorded     | , and a hint that names step 3  |
      | 1002 | from_step_out_of_range |                                 |

  @FRK-006 @release-0.5
  Scenario: A fork takes the function's current label, or the one it names
    Given the source of FRK-001, on code "v1"
    And the builder put "charge" with code "v2"
    When the operator forks the source from step 2
    Then the fork has code "v2"
    When the operator forks the source from step 2 with code "v1-hotfix"
    Then that fork has code "v1-hotfix"
    And the source still has code "v1"

  @FRK-007 @release-0.5
  Scenario: A fork of a triggered run keeps its event
    Given "charge" was put with trigger "order.placed", and an event "order.placed" created a run that failed
    When the operator forks that run from step 1
    Then a claim of the fork returns the whole event
    And listing runs by that event's ID gives the fork and its source
    And no event was emitted by the fork

  @FRK-008 @release-0.5
  Scenario: A fork with a repeated key answers the first fork
    Given the source of FRK-001
    When the operator forks it from step 2 with key "retry-1", twice, the second time from step 1
    Then both answers name one run, the second as a duplicate
    And that run has 1 step

  @FRK-009 @release-0.5
  Scenario: A fork's key is in the key space of started runs
    Given function "refund" with code "v1", and a run of "refund" started with key "k-1"
    And the source of FRK-001
    When the operator forks the source with key "k-1"
    Then the fork is refused as a conflict, with the reason idempotency_key_other_function
    Given a run of "charge" was started with key "k-2"
    When the operator forks the source with key "k-2"
    Then the answer is that started run, as a duplicate

  @FRK-010 @release-0.5
  Scenario: A fork starts with every count fresh
    Given "charge" was put with max_attempts 3
    And step 2 "pay" of a run failed 3 times, and the run failed naming it, at execution 3
    When the operator forks the run from step 2
    And an execution of the fork begins step 2 "pay"
    Then the engine answers run, with attempt 1
    And the fork reads with execution 1, no body failure and no lost lease

  @FRK-011 @release-0.5
  Scenario: A completed run can be forked, and stays completed
    Given an execution completed steps 1 "reserve" and 2 "pay" and completed the run
    When the operator forks the run from step 2
    Then the fork is queued with 1 step
    And the source is as it was, completed, but for one journal entry more

  @FRK-012 @release-0.5
  Scenario: A run that has not ended can be forked, and goes on
    Given an execution completed step 1 "reserve" and began step 2 "pay"
    When the operator forks the run from step 2
    Then the fork is queued with 1 step
    When the first execution completes step 2 and the run
    Then the source reads as completed with 2 steps

  @FRK-013 @release-0.5
  Scenario: A fork of a fork reads the first run's outcome
    Given run A completed step 1 "reserve" with output {"id": 7} and failed
    And run B is a fork of A from step 2, which completed step 2 "pay" with output {"paid": true} and failed
    When the operator forks B from step 3, as run C
    Then C's journal has carried entries for steps 1 and 2, with origins A and B
    And an execution of C that begins step 1 "reserve" is answered completed, with {"id": 7}

  @FRK-014 @release-0.5
  Scenario: A fork may begin a once step again
    Given an execution began step 1 "pay", marked once, and its lease's deadline passed
    And another execution was told "ironflowx.unknown_outcome" for step 1 and failed the run naming it
    When the operator forks the run from step 1
    And an execution of the fork begins step 1 "pay", marked once
    Then the engine answers run

  @FRK-015 @release-0.5
  Scenario: A carried once step is never begun again
    Given an execution completed step 1 "pay", marked once, with output {"charged": true}, and the run failed at step 2
    When the operator forks the run from step 2
    And three executions of the fork, each claiming after the one before released the run, begin step 1 "pay", marked once
    Then each is answered completed, with {"charged": true}

  @FRK-016 @release-0.5
  Scenario: Both journals show a fork
    Given the source of FRK-001, and the operator forked it from step 2
    When the operator reads the fork's journal
    Then it holds a forked entry, from the source and step 2, with the function and the source's input, then a carried entry for step 1 "reserve" with its output and its origin
    And both entries have the fork's time and the operator as their maker
    And replaying the entries gives the fork as the operator gets it
    When the operator reads the source's journal
    Then its last entry is forked, to the new run, at step 2, by the operator

  @FRK-017 @release-0.5
  Scenario: A fork whose code renames a carried step fails
    Given the source of FRK-001, and the operator forked it from step 2
    When an execution of the fork begins step 1 "hold"
    Then the fork reads as failed, with code "ironflowx.step_order", naming position 1, "reserve" and "hold"

  @FRK-018 @release-0.5
  Scenario: A fork needs the write scope, and a run that exists
    Given the source of FRK-001
    When a key with scope "read" alone forks it from step 2
    Then the fork is refused as permission denied
    When the executor forks it from step 2
    Then the fork is refused as permission denied
    When the operator forks a run that does not exist
    Then the fork is refused as not found

  @FRK-019 @release-0.5
  Scenario: A fork's end has its own event
    Given the source of FRK-001, and the operator forked it from step 2
    When an execution of the fork begins step 1 "reserve", is answered completed, and completes the run with 1 step
    Then the events hold one "ironflowx.run.failed" for the source and one "ironflowx.run.completed" for the fork

  @FRK-020 @release-0.5
  Scenario: A repeated fork key is checked after the fork's rules
    Given the source of FRK-001, and the operator forked it from step 2 with key "retry-2"
    When the operator forks it from step 1002 with key "retry-2"
    Then the fork is refused as invalid, with the reason from_step_out_of_range
    When the operator forks it from step 4 with key "retry-2"
    Then the fork is refused as invalid, with the reason steps_not_recorded
    And the source's journal holds one forked entry

  @FRK-021 @release-0.5
  Scenario: A start cannot reuse a fork's key for another function
    Given the source of FRK-001, and the operator forked it from step 2 with key "k-3"
    And function "refund" with code "v1"
    When the operator starts a run of "refund" with key "k-3"
    Then the start is refused as a conflict, with the reason idempotency_key_other_function, the message "this key made a run of another function" and the hint "use another key"
    And no run of "refund" exists
