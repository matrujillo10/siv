def paint_pass(reader, board):
    badge_number = reader.member_number()
    caption = str(badge_number)
    board.paint(caption)
