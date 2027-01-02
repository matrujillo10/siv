# Check which view loads the relation

An ID is already available as `customer_id` on an order. Reading
`customer.id` can force Django to fetch the full customer for each row.
Use the column directly for an ID, or load the customer on this view's
queryset if the serializer also needs a name. Another endpoint loading
the same relation does nothing for this request.

Confirm the endpoint's SQL count on one and many rows. A missing preload
is a reason to inspect that path. The policy sees declarations, while
Django can also change the queryset per request.
