import boto3


def upload(key, data):
    client = boto3.client("s3")
    client.put_object(Bucket="orders", Key=key, Body=data)
