"""Django model declarations and REST views for one data modeling app."""
RULE = "api.batch_relations"


def include(case, path):
    base = "products/data_modeling/backend/"
    return path.startswith((base + "models/", base + "presentation/views/")) and path.endswith(".py")
