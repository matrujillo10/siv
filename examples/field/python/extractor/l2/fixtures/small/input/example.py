class Middleware:
    pass


class EchoMiddleware:
    async def __call__(self, scope, receive, send):
        pass


class SyncMiddleware:
    def __call__(self, scope, send, receive, *, trace):
        pass


class MissingMiddleware:
    pass
