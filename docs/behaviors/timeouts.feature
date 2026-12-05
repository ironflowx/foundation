# Step and run timeouts in release 0.6: deadlines the engine fires without
# being asked, through Operations. "The engine fires its timers" calls fire_due
# on the engine the test holds, under either adapter. Conventions, adapters and
# what is out of scope: README.md. The rules these scenarios sample:
# ../architecture.md, "Timeouts" and "Fire".
# @pending marks what is not built yet: the runner reports it, and fails if it passes.

Feature: Nothing waits for ever

  Background:
    Given a fresh engine
    And an executor with scope "execute"
    And an operator with scopes "read" and "write"

  # ---- Step timeouts ----

  @TMR-020 @release-0.6 @pending
  Scenario: A step past its timeout fails that attempt and is retried
    Given function "charge" with code "v1", step_timeout_seconds 30 and max_attempts 3
    And an execution began step 1 "pay", and the engine answered run with timeout_at 30 seconds later
    When the clock moves 29 seconds and the engine fires its timers
    Then nothing is appended
    When the clock moves 1 more second and the engine fires its timers
    Then the run reads queued in a retry delay, with error code "ironflowx.step_timed_out" on step 1, attempt 1 of 3

  @TMR-021 @release-0.6 @pending
  Scenario: A step timeout is an entry by the engine, and its execution is over
    Given function "charge" with code "v1", step_timeout_seconds 30
    And an execution began step 1 "pay" and its step timed out
    When the operator reads the run's journal
    Then its last entry is step_failed, by embedder:engine, with "ironflowx.step_timed_out", attempt 1 and a due time
    And the execution's heartbeat is a conflict, "this execution timed out"

  @TMR-022 @release-0.6 @pending
  Scenario: A step reported before the fire counts
    Given function "charge" with code "v1", step_timeout_seconds 30
    And an execution began step 1 "pay"
    When the clock moves 31 seconds and the execution completes step 1 before the engine fires its timers
    Then the step is completed
    And the engine fires its timers and appends nothing

  @TMR-023 @release-0.6 @pending
  Scenario: A step reported after the fire is a conflict
    Given function "charge" with code "v1", step_timeout_seconds 30
    And an execution began step 1 "pay", and its step timed out
    When the execution completes step 1
    Then the engine refuses it as a conflict, "this execution timed out"
    And step 1 has no outcome

  @TMR-029 @release-0.6 @pending
  Scenario: A late failure report after a retried timeout is a conflict, not a retry
    Given function "charge" with code "v1", step_timeout_seconds 30 and max_attempts 3
    And an execution began step 1 "pay", and its step timed out, to be retried
    When the execution fails step 1 "pay" with code "declined", to be retried
    Then the engine refuses it as a conflict, "this execution timed out"
    And its release is a conflict too
    And the run's journal ends with the engine's step_failed

  @TMR-024 @release-0.6 @pending
  Scenario: A step that times out on its last attempt fails for good, and the code sees it
    Given function "charge" with code "v1", step_timeout_seconds 30 and max_attempts 1
    And an execution began step 1 "pay" and its step timed out
    Then the run reads queued, due now, and step 1 has failed for good with "ironflowx.step_timed_out"
    When a second execution claims the run and begins step 1 "pay"
    Then the engine answers failed with "ironflowx.step_timed_out"

  @TMR-025 @release-0.6 @pending
  Scenario: A once step that times out fails for good at once
    Given function "charge" with code "v1", step_timeout_seconds 30 and max_attempts 5
    And an execution began step 1 "pay" as once, and its step timed out
    Then step 1 has failed for good with "ironflowx.step_timed_out", attempt 1

  @TMR-026 @release-0.6 @pending
  Scenario Outline: The lower of the function's and the begin's timeout applies
    Given function "charge" with code "v1", step_timeout_seconds <function>
    When an execution begins step 1 "pay" with timeout_seconds <begin>
    Then the engine answers run with timeout_at <applied> after the begin

    Examples:
      | function | begin  | applied     |
      | 30       | 10     | 10 seconds  |
      | 30       | 60     | 30 seconds  |
      | absent   | 60     | 60 seconds  |
      | absent   | absent | no deadline |

  @TMR-027 @release-0.6 @pending
  Scenario: A step's deadline stops counting when its execution ends
    Given function "charge" with code "v1", step_timeout_seconds 30
    And an execution began step 1 "pay" and released the run
    When the clock moves 60 seconds and the engine fires its timers
    Then nothing is appended

  @TMR-028 @release-0.6 @pending
  @local
  Scenario: After a reopen a step timeout waits one lease length
    Given function "charge" with code "v1", step_timeout_seconds 30
    And an execution with a 60 second lease began step 1 "pay"
    When the engine is closed, the clock moves 120 seconds, and the engine is reopened
    And the engine fires its timers
    Then nothing is appended
    When the clock moves 60 seconds and the engine fires its timers
    Then step 1's attempt fails with "ironflowx.step_timed_out"

  # ---- Run timeouts ----

  @TMR-030 @release-0.6
  Scenario: A run nobody claims fails at its run timeout, with its end event
    Given function "charge" with code "v1", run_timeout_seconds 60
    And a run of "charge" was started and nobody claimed it
    When the clock moves 60 seconds and the engine fires its timers
    Then the run reads failed with error code "ironflowx.run_timed_out"
    And its journal's last entry is failed, by embedder:engine
    And event "ironflowx.run.failed" names the run

  @TMR-031 @release-0.6
  Scenario: A run timeout ends the execution that holds the run
    Given function "charge" with code "v1", run_timeout_seconds 60
    And an execution began step 1 "pay" of a run of "charge"
    When the clock moves 60 seconds and the engine fires its timers
    Then the run reads failed with "ironflowx.run_timed_out"
    And the execution's next call answers that the run has ended

  @TMR-032 @release-0.6 @pending
  Scenario: A run timeout fires during a sleep
    Given function "remind" with code "v1", run_timeout_seconds 60
    And a run of "remind" sleeps in step 1 "nap" for 3600 seconds
    When the clock moves 60 seconds and the engine fires its timers
    Then the run reads failed with "ironflowx.run_timed_out"

  @TMR-033 @release-0.6 @pending
  @local
  Scenario: Overdue run timeouts fire at once after a reopen, earliest first, in batches
    Given function "charge" with code "v1", run_timeout_seconds 60
    And 600 runs of "charge" were started, one a second
    When the engine is closed, the clock moves one day, and the engine is reopened
    And the engine fires its timers with limit 500
    Then 500 runs fail, the 500 started first, and next_due is in the past
    When the engine fires its timers again
    Then the other 100 fail and next_due is none

  @TMR-034 @release-0.6 @pending
  Scenario: A run with both timeouts due fails by its run timeout alone
    Given function "charge" with code "v1", step_timeout_seconds 30 and run_timeout_seconds 30
    And an execution began step 1 "pay" of a run of "charge" as soon as it was started
    When the clock moves 31 seconds and the engine fires its timers
    Then the run reads failed with "ironflowx.run_timed_out", and step 1 has no failure

  @TMR-035 @release-0.6 @pending
  Scenario: A put does not move a live run's deadline
    Given function "charge" with code "v1", run_timeout_seconds 60, and a run of it was started
    When the builder puts "charge" with run_timeout_seconds 3600
    And the clock moves 60 seconds and the engine fires its timers
    Then the run reads failed with "ironflowx.run_timed_out"

  @TMR-036 @release-0.6 @pending
  Scenario: A fork gets a fresh run timeout, and a relabel keeps the run's
    Given function "charge" with code "v1", run_timeout_seconds 60
    And a run of "charge" timed out
    When the operator forks it from step 1 after 30 seconds more
    Then the fork's deadline is 60 seconds after the fork was made
    Given another run of "charge" was started
    When the operator relabels it to "v2" 30 seconds later
    Then its deadline is unchanged

  @TMR-037 @release-0.6 @pending
  @local
  Scenario: Deadlines survive a reopen and a rebuilt store
    Given function "charge" with code "v1", run_timeout_seconds 3600, and a run of it was started
    When the engine is reopened in place, with read.db deleted
    Then the run's deadline is unchanged

  @TMR-038 @release-0.6 @pending
  @door:http
  Scenario: A served engine fires a run timeout with no request
    Given the engine is served with a host clock
    And function "charge" with code "v1", run_timeout_seconds 1, and a run of it was started
    When 3 seconds pass with no call
    Then the run reads failed with "ironflowx.run_timed_out"

  @TMR-039 @release-0.6
  Scenario Outline: A timeout out of range is refused
    When the builder puts "charge" with code "v1" and <field> <value>
    Then the engine refuses it as invalid

    @pending
    Examples:
      | field                | value    |
      | step_timeout_seconds | 86401    |

    Examples:
      | field                | value    |
      | run_timeout_seconds  | 31622401 |

  # ---- Explain ----

  @XPL-023 @release-0.6 @pending
  Scenario: A step timeout that will be retried is explained as a retry delay
    Given function "charge" with code "v1", step_timeout_seconds 30 and max_attempts 3
    And an execution began step 1 "pay" and its step timed out
    When the operator asks for an explanation of the run
    Then the reason is retry_delay, with step 1 "pay", attempt 1 of 3 and the error "ironflowx.step_timed_out"

  @XPL-024 @release-0.6 @pending
  Scenario: A timed-out run is explained as failed, with a fork from where it stood
    Given function "charge" with code "v1", run_timeout_seconds 60
    And an execution completed step 1 "reserve" and began step 2 "pay", and the run timed out
    When the operator asks for an explanation of the run
    Then the reason is failed, with the error "ironflowx.run_timed_out"
    And the one next is ForkRun from step 2

  @XPL-025 @release-0.6 @pending
  Scenario: A deadline that has passed but not fired is a fact, not a reason
    Given function "charge" with code "v1", run_timeout_seconds 60
    And a run of "charge" was started
    When the clock moves 61 seconds and the operator asks for an explanation before the engine fires its timers
    Then the reason is waiting_for_claim, with a deadline 60 seconds after the start
