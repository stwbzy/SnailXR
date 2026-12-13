CXX ?= g++
CXXFLAGS ?= -O2 -Wall -Wextra -Werror=return-type
OUT ?= snail-standable-host

all: $(OUT)

$(OUT): src/main.cpp vendor/openvr_driver.h
	$(CXX) -std=c++17 $(CXXFLAGS) -isystem vendor src/main.cpp -ldl -lpthread -o $(OUT)

clean:
	rm -f $(OUT)

.PHONY: all clean
