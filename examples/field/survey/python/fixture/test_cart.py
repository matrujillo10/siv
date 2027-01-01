import unittest


class TestCart(unittest.TestCase):
    def test_empty(self):
        self.assertEqual(sum([]), 0)

    def test_total(self):
        self.assertEqual(sum([3, 4]), 7)


class TestBasket(unittest.TestCase):
    def test_empty(self):
        self.assertFalse([])
