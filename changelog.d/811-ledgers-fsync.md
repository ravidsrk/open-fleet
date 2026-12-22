- **The events and decisions ledgers are fsynced after each append** (#811). A crash right after
  an append could lose the record; both engines now sync the file before reporting success, as
  the egress ledger already did, and a failed sync is a refusal.
