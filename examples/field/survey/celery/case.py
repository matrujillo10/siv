"""Only the worker's task package from the two pinned upstream trees."""
RULE = "worker.task_imported"


def include(case, path):
    return path.startswith("backend/app/integrations/celery/tasks/") and path.endswith(".py")
