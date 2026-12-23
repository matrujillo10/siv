"""Medium (options.json): a project-specific unit of work, decorator, I/O client and hook."""
import notifier
import uow
import unit_of_work


def push_all(order):
    notifier.push(order.id)


def checkout(order):
    with uow.start() as unit:
        unit.save(order)
        push_all(order)


def checkout_deferred(order):
    with uow.start() as unit:
        unit.save(order)
        uow.after_commit(lambda: notifier.push(order.id))


@unit_of_work.transactional
def cancel(order):
    order.cancel()
    notifier.push(order.id)
