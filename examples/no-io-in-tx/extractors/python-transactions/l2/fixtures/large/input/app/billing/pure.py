def total(order):
    return sum(line.price for line in order.lines)
