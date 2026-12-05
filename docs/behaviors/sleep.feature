# Sleep in release 0.6: a step that waits until a time and holds nothing while
# it waits, through Operations. Conventions, adapters and what is out of scope:
# README.md. The rules these scenarios sample: ../architecture.md, "Sleep".
# @pending marks what is not built yet: the runner reports it, and fails if it passes.

Feature: A run sleeps

  Background:
    Given a fresh engine
    And function "remind" with code "v1", no trigger and no policy
    And an executor with scope "execute"
    And an operator with scopes "read" and "write"

  @TMR-001 @release-0.6
  Scenario: A sleep queues the run until its due time and ends the execution
    Given an execution of a run of "remind" completed step 1 "load"
    When it begins step 2 "nap" with sleep_seconds 3600
    Then the engine answers sleeping, due one hour after the begin
    And the run reads queued, due then, with no lease
    And the execution's next begin-step is a conflict, "this execution is over"
    And its release answers the sleep's due time

  @TMR-002 @release-0.6
  Scenario: Nobody claims a sleeping run before its due time
    Given a run of "remind" sleeps in step 2 "nap" for 3600 seconds
    When the executor claims "remind@v1" with nothing else queued
    Then the claim waits
    When the clock reaches the due time
    Then the claim takes the run with execution 2

  @TMR-003 @release-0.6
  Scenario: After the due time the sleep completes once, with output null
    Given a run of "remind" slept in step 2 "nap" and execution 2 claimed it when due
    When execution 2 begins step 1 "load" and then step 2 "nap" with sleep_seconds 3600
    Then step 1 answers its recorded output, and step 2 answers completed with output null
    When execution 2 begins step 2 "nap" again
    Then it answers completed with output null and nothing is appended

  @TMR-004 @release-0.6
  Scenario: A sleep until a time that has passed completes at once
    Given an execution of a run of "remind"
    When it begins step 1 "nap" with sleep_until one minute ago
    Then the engine answers completed with output null
    And the execution goes on holding the run

  @TMR-005 @release-0.6
  Scenario: A sleep counts no attempt and loses no lease
    Given an execution of a run of "remind" failed step 1 "load" once, to be retried, and a later one completed it
    When the execution begins step 2 "nap" with sleep_seconds 60 and the run wakes and is claimed
    Then step 1's attempt count is 2, step 2's is 1, and the run has lost no lease

  @TMR-006 @release-0.6
  Scenario Outline: A sleep out of range, or with fields a sleep cannot have, is refused
    Given an execution of a run of "remind"
    When it begins step 1 "nap" with <fields>
    Then the engine refuses it as invalid with reason <reason>
    And nothing is appended

    Examples:
      | fields                                | reason                  |
      | sleep_seconds 0                       | sleep_out_of_range      |
      | sleep_seconds 31622401                | sleep_out_of_range      |
      | sleep_until 367 days ahead            | sleep_out_of_range      |
      | sleep_seconds 60 and once             | sleep_with_step_fields  |
      | sleep_seconds 60 and an input         | sleep_with_step_fields  |

    # timeout_seconds arrives with step timeouts.
    @pending
    Examples:
      | fields                                 | reason                 |
      | sleep_seconds 60 and timeout_seconds 5 | sleep_with_step_fields |

  @TMR-007 @release-0.6
  Scenario: A sleep that is still pending has no outcome, so a fork cannot carry it
    Given a run of "remind" sleeps in step 1 "nap" for 60 seconds
    When the operator reads the run's journal for position 1
    Then it holds one step_began, with sleep_until 60 seconds after its begin, and no step_completed
    When the operator forks the run from step 2
    Then the fork is refused as invalid with reason steps_not_recorded

  @TMR-008 @release-0.6 @local
  Scenario: A sleep survives a reopen, and the store rebuilt from the log
    Given a run of "remind" sleeps in step 2 "nap" for 3600 seconds
    When the engine is reopened in place, with read.db deleted
    Then the run reads queued, due at the same time
    And when the clock reaches it, a claim takes the run

  @TMR-009 @release-0.6
  Scenario: A sleeping run's journal shows the begin, the release and the wake
    Given a run of "remind" slept in step 1 "nap" and woke, and execution 2 completed the sleep
    When the operator reads the run's journal
    Then it holds created, claimed, step_began with sleep_until, released with that due time, claimed, step_completed with output null

  @TMR-010 @release-0.6
  Scenario: A relabel during a sleep keeps the due time, and a fork carries a completed sleep
    Given a run of "remind" sleeps in step 2 "nap" for 3600 seconds
    When the operator relabels it to "v2"
    Then it reads queued with code "v2", due at the same time
    Given the run woke, completed step 2 and failed for good in step 3
    When the operator forks it from step 3
    Then the fork carries step 2 "nap" with output null, and does not sleep again

  # ---- Explain ----

  @XPL-022 @release-0.6
  Scenario: A sleeping run is explained as sleeping
    Given a run of "remind" sleeps in step 2 "nap" for 3600 seconds
    When the operator asks for an explanation of the run
    Then the reason is sleeping, with due_at, step 2 "nap"
    And there is no next
    When the clock reaches the due time and the operator asks again
    Then the reason is waiting_for_claim, and queued_because is slept

  @XPL-026 @release-0.6
  Scenario: A relabelled sleeping run is still sleeping until its due time
    Given a run of "remind" sleeps in step 2 "nap" for 3600 seconds
    And the operator relabelled it to "v2"
    When the operator asks for an explanation of the run
    Then the reason is sleeping, with the same due_at
    When the clock reaches the due time and the operator asks again
    Then the reason is waiting_for_claim, and queued_because is relabelled
