- **Two updates of one mission session no longer overwrite each other** (#811). A gate approval and a
  phase advance that ran at the same time both reported success and one of them was lost. Each now
  holds a lock on the session from the load to the write, in both engines; one that cannot take it
  within 10 seconds is refused and changes nothing.
