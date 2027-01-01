package httprouter

import "net/http"

type Router struct{}

func (api *Router) HandlerFunc(group, key string, callback func(http.ResponseWriter, *http.Request)) {
	handler := http.HandlerFunc(callback)
	_ = handler
}
