import smtplib


def send_mail(to, body):
    server = smtplib.SMTP("localhost")
    server.sendmail("noreply@example.com", [to], body)
    server.quit()
