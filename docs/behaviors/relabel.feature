# Relabel in release 0.5: giving a run another way forward, through
# Operations. Conventions, adapters and what is out of scope: README.md. The
# rules these scenarios sample: ../architecture.md, "Relabel".
# @pending marks what is not built yet: the runner reports it, and fails if it passes.

Feature: Relabelling a run

  Background:
    Given a fresh engine
    And function "charge" with code "v1", no trigger and no policy
    And an executor with scope "execute"
    And an operator with scopes "read" and "write"

  # ---- Relabel ----

  @FRK-030 @release-0.5
  Scenario: A relabelled run is claimed by an executor of its new label
    Given a run of "charge" was started
    When the operator relabels the run to "v2"
    Then the answer is the run with code "v2", changed
    And the run keeps its ID, and reads as queued, due as before
    And an executor of "charge@v1" that claims with wait_seconds 0 gets no claim
    And an executor of "charge@v2" claims the run

  @FRK-031 @release-0.5
  Scenario: A relabel keeps a retry delay and every attempt count
    Given an execution failed step 1 "pay" twice, and the run is due in 2 seconds
    When the operator relabels the run to "v2"
    Then the run is due at the same time
    When the run is due and an execution of "charge@v2" begins step 1 "pay"
    Then the engine answers run, with attempt 3

  @FRK-032 @release-0.5
  Scenario: Relabelling a running run ends its execution
    Given an execution began step 1 "pay"
    When the operator relabels the run to "v2"
    Then the run reads as queued, due now, with no lost lease and no failure
    When the ended execution completes step 1
    Then the call is refused as a conflict, with the hint "this execution is over"
    And an execution of "charge@v2" that begins step 1 "pay" is answered run

  @FRK-033 @release-0.5
  Scenario: Relabelling to the label a run has changes nothing
    Given a run of "charge" was started
    When the operator relabels the run to "v1"
    Then the answer is the run, not changed
    And the ledger holds no more records than before

  @FRK-034 @release-0.5
  Scenario Outline: A run that has ended cannot be relabelled
    Given a run of "charge" that <ended>
    When the operator relabels the run to "v2"
    Then it is refused as a conflict, with the reason run_ended and the hint "this run has ended: fork it"
    And the run reads as it did before the relabel
    When the operator relabels the run to "v1", the label it has
    Then it is refused as a conflict, with the reason run_ended

    Examples:
      | ended     |
      | completed |
      | failed    |

  @FRK-035 @release-0.5 @local
  Scenario: A relabel gives the new code a fresh run of lost leases
    Given a run that lost its lease nine times in a row, and whose lease's deadline has passed again
    When the operator relabels the run to "v2"
    Then the run reads with no lost lease
    When an executor of "charge@v2" claims the run and its lease's deadline passes, and it is claimed again
    Then the run reads as running, with 1 lost lease

  @FRK-036 @release-0.5
  Scenario: A relabelled run replays its recorded steps, and an open once step is unknown
    Given an execution completed step 1 "reserve" with output {"id": 7} and began step 2 "pay", marked once
    When the operator relabels the run to "v2"
    And an execution of "charge@v2" begins step 1 "reserve"
    Then the engine answers completed, with {"id": 7}
    When it begins step 2 "pay", marked once
    Then the engine answers failed, with code "ironflowx.unknown_outcome"

  @FRK-037 @release-0.5
  Scenario: A relabel needs the write scope, a valid label and a run that exists
    Given a run of "charge" was started
    When a key with scope "read" alone relabels the run to "v2"
    Then it is refused as permission denied
    When the operator relabels the run to "v 2"
    Then it is refused as invalid
    When the operator relabels a run that does not exist to "v2"
    Then it is refused as not found

  @FRK-038 @release-0.5
  Scenario: Runs list by code label
    Given three runs of "charge" on "v1", of which the operator relabelled one to "v2"
    When the operator lists runs with code "v1", and with code "v2" and status "queued"
    Then the first page holds the two runs on "v1" and the second the relabelled one

  @FRK-039 @release-0.5
  Scenario: The journal shows a relabel
    Given an execution began step 1 "pay", and the operator relabelled the run to "v2"
    When the operator reads the run's journal
    Then its last entry is relabelled, from "v1" to "v2", with execution 1, by the operator

  @FRK-040 @release-0.5
  Scenario: The calls of an execution that a relabel ended
    Given an execution completed step 1 "reserve" with output {"id": 7} and began step 2 "pay"
    When the operator relabels the run to "v2"
    And the ended execution completes step 1 again
    Then the engine answers completed, with {"id": 7}
    When it completes step 2, and releases the run
    Then each is refused as a conflict, with the hint "this execution is over"
    When it sends a heartbeat for its lease
    Then the heartbeat is answered, and its result for that lease is a conflict, with the hint "this execution is over"
    And the run is as it was
    When an execution of "charge@v2" claims the run, and the ended execution completes step 1 again
    Then it is refused as a conflict, with the hint "this execution was superseded: stop working on this run"

  @FRK-041 @release-0.5
  Scenario: Relabelling a running run to the label it has leaves it running
    Given an execution began step 1 "pay"
    When the operator relabels the run to "v1"
    Then the answer is the run, not changed, and it reads as running
    And the execution's completion of step 1 is accepted

  @FRK-043 @release-0.5
  Scenario: A relabel sent if unheld is refused while an execution holds the run
    Given an execution began step 1 "pay"
    When the operator relabels the run to "v2" if unheld
    Then it is refused as a conflict, with the reason run_held and the hint "an execution holds this run"
    And the run reads as it did before the relabel
    When the executor renews its lease past its first deadline, and the operator relabels the run to "v2" if unheld
    Then it is refused as a conflict, with the reason run_held and the hint "an execution holds this run"
    And the execution's completion of step 1 is accepted

  @FRK-042 @release-0.5 @pending
  Scenario: A relabel sent if unheld does not take a run from an executor
    Given a run of "charge" was started, and the builder put "charge" with code "v2"
    And the operator asked for an explanation of the run, which offers RelabelRun with if_unheld
    When an executor claims the run and begins step 1 "pay", marked once
    And the operator sends the explanation's next, its request unchanged
    Then it is refused as a conflict, with the reason run_held and the hint "an execution holds this run"
    And the run is as it was, and the execution's completion of step 1 is accepted
    Given the execution's lease's deadline passed, and the operator asked for an explanation again
    When the executor sends a heartbeat for its lease, and the operator sends that next
    Then it is refused as a conflict, with the reason run_held and the hint "an execution holds this run"
    When the operator relabels the run to "v2" without if_unheld
    Then the run reads as queued, on "v2"
