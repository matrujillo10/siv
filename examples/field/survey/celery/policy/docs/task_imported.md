# Load the task when the worker starts

The task decorator runs when Python imports its module. Follow the
`imports` edges from an entry module to the module that defines the
reported task. Import it from the package initializer or another module
on that path. A task defined in the initializer itself needs no edge.

Listing a name in `__all__`, routing a message to a queue or importing
the task from a test does not create that path. Start a fresh worker
and check its registry too. The static rule cannot tell whether imports
succeed or a worker actually consumes the queue.
