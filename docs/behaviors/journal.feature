# The journal in release 0.5: the entries about one run, in order, through
# Operations. Conventions, adapters and what is out of scope: README.md. The
# rules these scenarios sample: ../architecture.md, "The journal".

Feature: Reading what a run did

  Background:
    Given a fresh engine
    And function "charge" with code "v1", no trigger and no policy
    And an executor with scope "execute"
    And an operator with scopes "read" and "write"

  # ---- What a journal holds ----

  @JRN-001 @release-0.5
  Scenario: A journal lists everything a run did, oldest first
    Given a run of "charge" was started by the operator
    And an execution completed step 1 "reserve" with output {"id": 7} and completed the run with output {"ok": true}
    When the operator reads the run's journal
    Then its entries are, in order:
      | number | kind           | by           |
      | 1      | created        | the operator |
      | 2      | claimed        | the executor |
      | 3      | step_began     | the executor |
      | 4      | step_completed | the executor |
      | 5      | completed      | the executor |
    And every entry has the time of its record
    And replaying the entries gives the run as the operator gets it

  @JRN-002 @release-0.5
  Scenario: A journal holds every step's input and output, byte for byte
    Given an execution began step 1 "reserve" with input {"sku":  "a", "n": 9007199254740993}
    And it completed the step with output {"id":  9007199254740993}
    When the operator reads the run's journal
    Then the step_began entry has that input, byte for byte
    And the step_completed entry has that output, byte for byte

  @JRN-003 @release-0.5
  Scenario: Every failure of a step is on the journal's first page, each with its own message
    Given 3 executions each failed step 1 "pay" with code "declined" and a message that names its number, the last for good
    When the operator reads the first page of the run's journal
    Then it holds 3 step_began and 3 step_failed entries, the failures with attempts 1 to 3 and each its own message
    And the last one is final

  @JRN-003 @release-0.5 @local
  Scenario: Every failure of a step is in the journal, not only the last
    Given "charge" was put with max_attempts 13
    And 13 executions each failed step 1 "pay" with code "declined" and a message that names its number
    When the operator reads the run's journal for position 1 with a limit of 200
    Then it holds 13 step_began and 13 step_failed entries, the failures with attempts 1 to 13 and each its own message
    And the last one is final
    When the operator reads it again with no limit and follows the next cursor
    Then the two pages hold the same 26 entries

  @JRN-004 @release-0.5
  Scenario: A lost lease shows on the claim that took the run
    Given an execution began step 1 "pay" and its lease's deadline passed
    When another executor claims the run
    Then the journal's last entry is claimed, with execution 2, lost_lease true and lost_leases 1

  @JRN-005 @release-0.5
  Scenario: A release is an entry
    Given an execution began step 1 "pay" and released its run
    When the operator reads the run's journal
    Then its last entry is released, with execution 1 and the time the run is due

  @JRN-006 @release-0.5
  Scenario: A heartbeat adds no entry
    Given an execution began step 1 "pay"
    And the operator read the run's journal
    When the executor sends 5 heartbeats for its lease
    Then the journal is as it was
    And the run reads with a later lease deadline
    And replaying the entries gives the run as the operator gets it

  @JRN-007 @release-0.5
  Scenario: A run just started has one entry
    Given a run of "charge" was started
    When the operator reads the run's journal
    Then it holds one entry, created, with the run's input

  @JRN-008 @release-0.5
  Scenario: The journal of a failed run ends with its failure
    Given an execution failed step 1 "pay" for good with code "declined"
    And it failed the run naming step 1
    When the operator reads the run's journal
    Then its last two entries are step_failed, final, and failed, both with code "declined"

  @JRN-009 @release-0.5
  Scenario: Every run has a journal, with nothing to switch on
    Given function "plain" with code "v1", put with a name, a label and nothing else
    And an execution of "plain" completed one step and the run
    When the operator reads that run's journal
    Then it holds the run's five entries

  # ---- Reading it ----

  @JRN-010 @release-0.5
  Scenario: A journal can be read for one step
    Given an execution completed steps 1 "reserve", 2 "pay" and 3 "ship"
    When the operator reads the run's journal for position 2
    Then it holds the step_began and step_completed entries of "pay" and no other
    When the operator reads the run's journal for position 9
    Then the page is empty
    When the operator reads the run's journal for position 0
    Then the read is refused as invalid, with the reason position_out_of_range

  @JRN-011 @release-0.5
  Scenario: A journal pages by cursor, and a page stops at 3 MiB of payload
    Given an execution completed 30 steps with small outputs
    When the operator reads the run's journal with no limit
    Then the page holds entries 1 to 20 and has a next page
    When the operator follows the next cursor with a limit of 200
    Then the page holds the rest and has no next page
    And replaying the pages read gives the run as the operator gets it
    Given another execution completed 8 steps, each with an output of 500,000 bytes
    When the operator reads that run's journal with a limit of 200
    Then the page stops before its payloads pass 3 MiB, and has a next page

  @JRN-012 @release-0.5
  Scenario: The entries up to a time give the run as it was then
    Given an execution completed step 1 "reserve", then failed step 2 "pay" and was retried, then completed step 2 and the run
    When the operator replays the journal's entries up to the retry
    Then they give a queued run with 2 steps, step 2 open, and one failure of step 2

  @JRN-013 @release-0.5 @local
  Scenario: A journal is the same after the read store is rebuilt
    Given three runs of "charge", one completed, one failed and one queued for a retry
    And the operator read each run's journal
    When the engine is closed, its read store is deleted, and it is opened again
    Then each run's journal is as it was, entry for entry

  @JRN-014 @release-0.5
  Scenario: Reading a journal needs the read scope
    Given a run of "charge" was started
    When the executor reads the run's journal
    Then the read is refused as permission denied
    When a key with scope "read" alone reads the run's journal
    Then it holds one entry

  @JRN-015 @release-0.5
  Scenario: An unknown run's journal is not found
    When the operator reads the journal of a run that does not exist
    Then the read is refused as not found

  @JRN-017 @release-0.5
  Scenario: Another run's cursor is refused
    Given two runs of "charge", each with more than 20 entries
    When the operator reads the second run's journal with the first run's next cursor
    Then the read is refused as invalid

  @JRN-016 @release-0.5
  Scenario: A failure outside any step is an entry
    Given an execution completed step 1 "reserve", then failed the run with code "bug", to be retried
    When the operator reads the run's journal
    Then its last entry is body_failed, with execution 1, code "bug", attempt 1 and the time the run is due

  @JRN-016 @release-0.5
  Scenario: A failure outside any step is in no step's journal
    Given an execution completed step 1 "reserve", then failed the run with code "bug", to be retried
    When the operator reads the run's journal
    Then its last entry is body_failed, with execution 1, code "bug", attempt 1 and the time the run is due
    And reading the journal for position 1 does not hold it

  # ---- Waiting for a run to change ----

  @JRN-018 @release-0.7
  Scenario: A run reads with its journal length, which a heartbeat leaves as it was
    Given an execution began step 1 "pay"
    Then the run reads with a journal length of 3
    When the executor sends 5 heartbeats for its lease
    Then the run reads with a journal length of 3

  @JRN-019 @release-0.7
  Scenario Outline: A read that names another journal length than the run's answers at once
    Given an execution began step 1 "pay"
    When the operator reads the run, having seen a journal length of <seen>, waiting up to 20 seconds
    Then the read answers the run with a journal length of 3, without waiting

    Examples:
      | seen |
      | 1    |
      | 9    |

  @JRN-020 @release-0.7
  Scenario: A waiting read answers the run as it is when nothing commits
    Given an execution began step 1 "pay"
    When the operator reads the run, having seen a journal length of 3, waiting up to 1 second
    Then the read answers the run with a journal length of 3, after waiting 1 second

  @JRN-021 @release-0.7
  Scenario: A waiting read answers once the run changes
    Given an execution began step 1 "pay"
    And the operator is waiting on a read of the run, having seen a journal length of 3
    When the executor completes step 1
    Then the read answers the run with a journal length of 4, without waiting for the end

  @JRN-022 @release-0.7
  Scenario Outline: A read with no wait answers at once, as before
    Given an execution began step 1 "pay"
    When the operator reads the run, <asking>
    Then the read answers the run with a journal length of 3, without waiting

    Examples:
      | asking                                                 |
      | having seen a journal length of 3, with no wait        |
      | waiting up to 0 seconds, having seen no journal length |

  @JRN-023 @release-0.7
  Scenario Outline: A wait outside the rules is refused
    Given an execution began step 1 "pay"
    When the operator reads the run, <asking>
    Then the read of the run is refused as invalid, with <reason>, the message "<message>" and <hint>

    Examples:
      | asking                                                      | reason                                      | message                                             | hint                                                        |
      | waiting up to 5 seconds, having seen no journal length      | the reason wait_without_seen_journal_length | a wait needs the journal length the caller last saw | the hint "read the run, then wait from its journal_length" |
      | having seen a journal length of 3, waiting up to 21 seconds | no reason                                   | a wait is 0 to 20 seconds                           | no hint                                                     |
