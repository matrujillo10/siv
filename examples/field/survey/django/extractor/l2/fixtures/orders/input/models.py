class Order:
    buyer = models.ForeignKey(Customer)
    seller = models.ForeignKey(Customer)
