# Middleware entry point

The server passes a scope, a receiver and a sender in that order. Reversing
the last two slots routes messages to the wrong callable. Define an async
instance method with the positional names `self, scope, receive, send`. Give
keyword-only arguments defaults. If the report points to the class itself,
check for a missing or inherited method. This local convention requires
a direct definition.
