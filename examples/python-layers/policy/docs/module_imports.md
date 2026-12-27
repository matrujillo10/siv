# Module boundaries

Use the local service from a controller. A service may import its own database code,
another service or a client. Only a database module may import another module's table
definitions. Keep shared utilities independent of feature modules.
