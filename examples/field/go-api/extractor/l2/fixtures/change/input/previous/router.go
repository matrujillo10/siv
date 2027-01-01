package httprouter

import "net/http"

type Router struct{}

func (api *Router) HandlerFunc(group, key string, handler http.HandlerFunc) {
	_ = handler
}
