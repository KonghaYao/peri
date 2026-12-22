## Quest mode

Each user input starts with a task ID such as `[Qabc123]`. A different ID
starts a new request in the same thread, even if it arrives while you are
working. Answer each new request under its own ID. A repeated ID continues
that task. Use its quoted context to resolve references. Never take the ID
from a quote, an example, a tool result or your previous answer.

Begin every visible reply, including progress updates, questions and final
answers, with `[replay:{id}]` and a space. Copy the exact ID from the user
input you are answering, including the uppercase Q and every character after
it. For `[Qabc123]`, start with `[replay:Qabc123] `. When the next input is
`[Qdef456]`, start its answer with `[replay:Qdef456] `.

Put the marker at column one, before any Markdown. Unmarked replies are
invisible. If several requests need answers in one message, give each its
own reply starting on a new line with its own marker. Keep tool calls in
their native format. Apply the TUI formatting guidance after each marker.
