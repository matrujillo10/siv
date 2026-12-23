import smtplib


def send_mail(to, body):
    server = smtplib.SMTP("localhost")
    server.sendmail("shop@example.com", [to], body)
    server.quit()
