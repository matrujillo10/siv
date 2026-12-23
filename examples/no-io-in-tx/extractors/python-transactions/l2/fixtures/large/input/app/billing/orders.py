import functools
from sqlalchemy.orm import Session, sessionmaker
from sqlalchemy.ext.asyncio import AsyncSession
from django.db import transaction as dj_tx

import app.infra as infra
from .base import BaseService
from . import pure

SessionLocal = sessionmaker()


class OrderService(BaseService):
    def place(self, order):
        with SessionLocal.begin() as session:
            session.add(order)
            self.finalize(order)

    def finalize(self, order):
        super().audit(order)
        pure.total(order)

    def place_deferred(self, order):
        with SessionLocal() as session, session.begin():
            session.add(order)
            dj_tx.on_commit(functools.partial(self.announce, order))

    def place_helper(self, order):
        def local_notify():
            infra.send_mail(order.email, "local")

        with SessionLocal.begin() as session:
            session.add(order)
            local_notify()

    @classmethod
    def build(cls):
        return cls()


async def place_async(session: AsyncSession, order):
    service = OrderService()
    async with session.begin():
        session.add(order)
        service.finalize(order)
        OrderService().place_helper(order)


def clean(session: Session, order):
    with session.begin():
        session.add(order)
        pure.total(order)
