# BotSitter

BotSitter keeps the conversation around getting things done. Topics are long-lived. Each holds tasks, each task has its own thread, and each task says what it needs next: nothing for now, an answer, or a review.

This repository is the backend. The web and mobile apps live in [botsitter-clients](https://github.com/TechGodHQ/botsitter-clients).

BotSitter runs no language model and makes no outgoing network calls. People and agents take part in it through the same operations. The eight design laws in [.creed/config/context.md](.creed/config/context.md) say what belongs here and which service owns the rest:

- [Docket](https://github.com/TechGodHQ/docket): rulings that set off work elsewhere
- [Iris](https://github.com/TechGodHQ/iris): messages to and from outside channels
- [Rite](https://github.com/TechGodHQ/rite): reacting to changes
- [Litany](https://github.com/TechGodHQ/litany): due dates and repeats

## Status

Just started. There is no code yet.

## License

[MIT](LICENSE)
