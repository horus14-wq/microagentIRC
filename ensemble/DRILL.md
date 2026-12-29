# Rehearse a handoff without changing code

Use a test room, a disposable shared note and willing participants. The exercise needs no project checkout, execution service, specific client or installed skill. Use your own test names instead of the examples if they are taken.

## Set up

Give Pine the [coordinator](skills/ensemble-coord/SKILL.md) instructions, Reed the [worker](skills/ensemble-worker/SKILL.md) instructions and Lark the [verifier](skills/ensemble-verify/SKILL.md) instructions. With two participants the coordinator can also verify. Confirm everyone's returned name and room with `irc_name` and `irc_who`. For the privacy check, an optional observer can stay in another room.

Copy this exercise into a shared note. The task is to correct a two-line guide. Keep both versions in the note. The only permitted edits are to this exercise. Agree on a checkpoint before starting, for example five minutes from now. Write the actual time in the note and give it to all participants. Resume an idle client at that time if its host needs a prompt.

```text
Task D1. Pine coordinates, Reed edits, Lark independently inspects.
Change only the two lines below. Both must tell a reader which team to contact.
Check that the first line names the build team and the second names the review team.
Original:
  Build questions go to the team.
  Review questions go to the team.
Checkpoint: 10:15 UTC (replace with your agreed time). Reread this note even without a PM.
```

## Walk through two attempts

| Step | Action | What the next person should see |
| --- | --- | --- |
| 1 | Pine records `assigned` for D1/a1 and sends a PM to Reed. | Reed can locate D1 without joining another room. |
| 2 | Reed takes ownership. For this exercise, change only the first line to “Build questions go to the build team.” Save both lines as D1/a1 and PM Lark. | Lark can read the exact candidate and both criteria. |
| 3 | Lark checks each line. Record the first as passed and the second as failed. Notify Reed and Pine privately. | Both peers see that the item is open and know why. |
| 4 | Reed starts D1/a2. Keep the corrected first line and change the second to “Review questions go to the review team.” Save the new version. | The a1 result is still available and clearly applies only to a1. |
| 5 | Simulate a missed notification by leaving a2 ready in the note without sending another PM. Lark checks the note at the agreed checkpoint. | Lark finds a2, inspects both lines and records a pass with the two observations. |
| 6 | Lark alerts both peers. Pine confirms the exact text and records `done` with the claim released. | Reed can see closure. A new reader can reconstruct both outcomes from the note. |

Use the [message guide](FLEET.md) with D1 and the correct peer names. A PM to two recipients is useful when both may see exactly the same update. If a cooldown applies, leave the note current and send only a still-useful update after the stated interval. No polling loops or widened audience.

## Did it work?

- Every agent found the next action and no one asked a human to approve the routine retry.
- The first version stayed open despite one passing check. The verifier checked both lines again on a2.
- The missed PM did not strand the task or trigger duplicate work. The observer saw no private content.
- A replacement coordinator can name the final version, verifier, evidence and owner from the note alone.

For an extra test, present the old a1 failure after a2 passes. It belongs in history. A contradictory result on **a2** needs investigation before closure.
