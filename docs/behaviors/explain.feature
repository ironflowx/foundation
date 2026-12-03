# Explain in release 0.5: why a run is where it is, and what would move it,
# through Operations. Conventions, adapters and what is out of scope:
# README.md. The rules these scenarios sample: ../architecture.md, "Explain".
# @pending marks what is not built yet: the runner reports it, and fails if it passes.

Feature: Asking why a run is where it is

  Background:
    Given a fresh engine
    And function "charge" with code "v1", no trigger and no policy
    And an executor with scope "execute"
    And an operator with scopes "read" and "write"

  # ---- A run that waits ----

  @XPL-001 @release-0.5
  Scenario: A run nobody has claimed is waiting for a claim
    Given a run of "charge" was started
    When the operator asks for an explanation of the run
    Then the reason is waiting_for_claim, since the run's due time
    And queued_because is created, code is "v1" and leased_on_label is 0
    And there is no next

  @XPL-002 @release-0.5
  Scenario: An explanation says whether any executor serves the run's label
    Given two runs of "charge" were started, and the executor claimed the first and began step 1 "pay"
    When the operator asks for an explanation of the second run
    Then the reason is waiting_for_claim and leased_on_label is 1
    Given the builder put "charge" with code "v2" and started a third run
    When the operator asks for an explanation of the third run
    Then leased_on_label is 0
    When the first run's lease passes its deadline and the operator asks about the second run again
    Then leased_on_label is 0

  @XPL-003 @release-0.5
  Scenario: A run on an old label is offered a relabel
    Given a run of "charge" was started
    And the builder put "charge" with code "v2"
    When the operator asks for an explanation of the run
    Then the reason is waiting_for_claim, with code "v1" and function_code "v2"
    And the one next is RelabelRun with the run, code "v2" and if_unheld, needing scope "write"

  @XPL-004 @release-0.5
  Scenario: A run between attempts is in a retry delay
    Given an execution failed step 1 "pay" with code "declined", to be retried
    When the operator asks for an explanation of the run
    Then the reason is retry_delay, with step 1 "pay", attempt 1 of 10, the error "declined" and the due time
    And there is no next
    When the run is due and the operator asks again
    Then the reason is waiting_for_claim, and queued_because is retried

  @XPL-005 @release-0.5
  Scenario: A run an executor holds is leased
    Given an execution began step 1 "pay"
    When the operator asks for an explanation of the run
    Then the reason is leased, with execution 1, the executor's key, the lease's deadline and step 1 "pay"
    And there is no next

  @XPL-006 @release-0.5
  Scenario: A run whose lease has passed its deadline says so
    Given an execution began step 1 "pay" and its lease's deadline passed
    When the operator asks for an explanation of the run
    Then the reason is lease_lapsed, with the deadline, the time a claim may take it, lost_leases 0 of 10 and step 1 "pay"
    And the run still reads as running

  @XPL-007 @release-0.5
  Scenario: A completed run needs nothing
    Given an execution completed the run
    When the operator asks for an explanation of the run
    Then the reason is completed, with the time it ended
    And there is no next

  # ---- A run that failed ----

  @XPL-008 @release-0.5
  Scenario: A run that failed at a step is offered a fork from that step
    Given an execution completed step 1 "reserve", failed step 2 "pay" for good, and failed the run naming step 2
    When the operator asks for an explanation of the run
    Then the reason is failed, with the run's error and step 2 "pay"
    And the one next is ForkRun with the run and from_step 2, needing scope "write"

  @XPL-009 @release-0.5
  Scenario: A run that failed on a changed step order is offered a fork from the changed step
    Given an execution completed steps 1 "reserve" and 2 "pay" and released its run
    When another execution begins step 1 "reserve", then step 2 "charge"
    And the operator asks for an explanation of the run
    Then the reason is failed, with code "ironflowx.step_order" and step 2
    And the one next is ForkRun with from_step 2

  @XPL-010 @release-0.5
  Scenario: A fork that would repeat a once step says so
    Given an execution began step 1 "pay", marked once, and its lease's deadline passed
    And another execution began step 1 "pay", was told "ironflowx.unknown_outcome", and failed the run naming step 1
    When the operator asks for an explanation of the run
    Then the one next is ForkRun with from_step 1
    And its effect says that it begins the once step "pay" again

  @XPL-011 @release-0.5
  Scenario: A run whose body failed is offered a fork that keeps every recorded step
    Given an execution completed steps 1 "reserve" and 2 "pay", then failed the run for good with code "bug"
    When the operator asks for an explanation of the run
    Then the reason is failed, with code "bug" and no step
    And the one next is ForkRun with from_step 3

  @XPL-012 @release-0.5 @local
  Scenario: A run that lost ten executors is offered a fork from its open step
    Given an execution completed step 1 "reserve" and began step 2 "pay"
    And the run lost its lease ten times in a row
    When the operator asks for an explanation of the run
    Then the reason is failed, with code "ironflowx.executor_lost"
    And the one next is ForkRun with from_step 2

  # ---- Every explanation ----

  @XPL-013 @release-0.5
  Scenario Outline: A next sent as it stands is accepted
    Given the run of <scenario>
    When the operator sends the explanation's next, its request unchanged
    Then the engine accepts it
    And explaining the run it changed or made gives the reason waiting_for_claim

    Examples:
      | scenario |
      | XPL-003  |
      | XPL-018  |

  @XPL-013 @release-0.5
  Scenario Outline: A next sent as it stands is accepted, of a failed run
    Given the run of <scenario>
    When the operator sends the explanation's next, its request unchanged
    Then the engine accepts it
    And explaining the run it changed or made gives the reason waiting_for_claim

    Examples:
      | scenario |
      | XPL-008  |
      | XPL-009  |
      | XPL-010  |
      | XPL-011  |

  @XPL-013 @release-0.5 @local
  Scenario Outline: A next sent as it stands is accepted, of a failed run only the engine adapter makes
    Given the run of <scenario>
    When the operator sends the explanation's next, its request unchanged
    Then the engine accepts it
    And explaining the run it changed or made gives the reason waiting_for_claim

    Examples:
      | scenario |
      | XPL-012  |
      | XPL-019  |
      | XPL-020  |

  @XPL-014 @release-0.5 @local
  Scenario: An explanation changes nothing and answers the same twice
    Given runs of "charge" that are queued, in a retry delay, leased, completed and failed
    When the operator asks for an explanation of each, twice, with no time passing
    Then the two answers for each run are the same
    And the ledger holds no more records than before

  @XPL-015 @release-0.5
  Scenario: A read-only key is told what would help, and the scope it needs
    Given the run of XPL-003
    When a key with scope "read" alone asks for an explanation of the run
    Then the one next is RelabelRun, needing scope "write"
    When that key sends the next
    Then it is refused as permission denied
    When the executor asks for an explanation of the run
    Then the explanation is refused as permission denied

  @XPL-015 @release-0.5
  Scenario: A read-only key is told the fork a failed run needs, and the scope it needs
    Given the run of XPL-008
    When a key with scope "read" alone asks for an explanation of the run
    Then the one next is ForkRun, needing scope "write"
    When that key sends the next
    Then the fork is refused as permission denied

  @XPL-016 @release-0.5
  Scenario: An unknown run is not found
    When the operator asks for an explanation of a run that does not exist
    Then the explanation is refused as not found

  @XPL-017 @release-0.5
  Scenario: A run whose body failed and is retried is in a retry delay, of the body
    Given an execution completed step 1 "reserve", then failed the run with code "bug", to be retried
    When the operator asks for an explanation of the run
    Then the reason is retry_delay, of the body, with attempt 1 of 10, the error "bug" and the due time
    And there is no next

  @XPL-018 @release-0.5
  Scenario: A run whose lease lapsed on an old label is offered a relabel
    Given an execution began step 1 "pay" and its lease's deadline passed
    And the builder put "charge" with code "v2"
    When the operator asks for an explanation of the run
    Then the reason is lease_lapsed, with code "v1" and function_code "v2"
    And the one next is RelabelRun with the run, code "v2" and if_unheld, needing scope "write"

  @XPL-019 @release-0.5 @local
  Scenario: A run that asked for too many steps is offered a fork from the start
    Given an execution completed 1,000 steps and began step 1,001, which failed the run with "ironflowx.too_many_steps"
    When the operator asks for an explanation of the run
    Then the one next is ForkRun with from_step 1

  @XPL-020 @release-0.5 @local
  Scenario: A run that failed after its last step is offered a fork that carries all 1,000
    Given an execution completed 1,000 steps, then failed the run for good with code "bug"
    When the operator asks for an explanation of the run
    Then the one next is ForkRun with from_step 1001
    When the operator sends it and an execution of the fork begins step 1,000
    Then the engine answers completed, with the source's output

  @XPL-021 @release-0.5
  Scenario Outline: A waiting run says the last thing that left it queued
    Given <history>
    When the run is due and the operator asks for an explanation of it
    Then the reason is waiting_for_claim, and queued_because is <because>

    Examples:
      | history                                                                             | because    |
      | an execution began step 1 "pay" and released its run                                | released   |
      | an execution began step 1 "pay", and the operator relabelled the run to "v2"        | relabelled |
      | an execution failed step 1 "pay", to be retried, and the run was relabelled to "v2" | relabelled |

  @XPL-021 @release-0.5
  Scenario Outline: A waiting fork says the last thing that left it queued
    Given <history>
    When the run is due and the operator asks for an explanation of it
    Then the reason is waiting_for_claim, and queued_because is <because>

    Examples:
      | history                                                                   | because  |
      | the source of FRK-001, forked from step 2: the fork                       | forked   |
      | the source of FRK-001, forked from step 2: the fork, claimed and released | released |
