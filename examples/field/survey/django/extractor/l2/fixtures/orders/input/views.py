class OrderSerializer(serializers.ModelSerializer):
    buyer_id = serializers.IntegerField(source="buyer.id")
    contact = serializers.SerializerMethodField()

    class Meta:
        model = Order
        fields = ["buyer_id", "contact"]

    def get_contact(self, order):
        return order.seller.email


class Orders(viewsets.ModelViewSet):
    serializer_class = OrderSerializer
    queryset = Order.objects.select_related("seller").all()
