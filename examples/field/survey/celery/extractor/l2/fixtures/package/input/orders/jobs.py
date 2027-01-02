from celery import shared_task as job


@job(name="orders.post")
def publish():
    pass


@job
def cancel():
    pass
