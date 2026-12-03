# ClaudeDock

## Review finished work

When you finish a task that changed code, run the `review` skill without being asked. Run it after your own checks pass and before you report that the task is done or commit it.

- Run it once per task. The fixes that come out of a review do not need another review.
- Skip it when the task changed no code, for example when it only changed documentation or answered a question.
- If the working tree also has changes that are not from this task, pass the skill the list of files you changed.
- Skip it when the user says to skip it.
- A subagent never runs it. Only the main session does.
