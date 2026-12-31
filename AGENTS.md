# BotSitter: context and design laws

BotSitter keeps the conversation around getting things done: topics, tasks, messages, and what each task needs next. Clients show it. Agents and people take part in it.

## Law 1: It keeps the conversation
Topics, folders, tasks, messages written in BotSitter, questions and their answers, unread marks, and the status of each task live here and nowhere else.
Test: if a second service would have to store the same fact, one of the two is wrong.

## Law 2: It never thinks
No LLM runs inside it: no summaries, titles, sorting or status guesses. Agents and people are both participants and use the same operations. A status changes because a participant set it, or by a fixed rule (answering a question sets the task to working).

## Law 3: It never acts elsewhere
A yes that sets off a named action by a named worker is a Docket ruling, filed in Docket by the agent that wants it. Picking between options or answering a question is a BotSitter question.
Test: if it has a target, an operation and a recommendation, it is Docket's.

## Law 4: It never delivers outside messages
Email, Telegram, SMS and any other channel go through Iris, alerts included.

## Law 5: Clients own nothing
Clients show what the services hold. A client may keep an unsent draft and its gateway address, and nothing another device would miss. No client-only rule decides what a task needs.

## Law 6: It never wakes anyone
It publishes an ordered stream of changes. Rite, or a participant that follows the stream itself, decides who hears about it.

## Law 7: It links, never copies
A Docket ruling or an Iris thread appears as a link (service, id). The client reads it live from its owner. No copied text or status is stored.

## Law 8: It never schedules
A task here has no due date and no repeat. Those belong to Litany.

## The check
Laws 2, 3, 4 and 6 share one test: the server makes no outgoing network calls. CI fails if a network client becomes a dependency of the server.
