# clases.py - clases con instancias estáticas.
#
# Cada instancia reserva sus campos en RAM y sus métodos se
# compilan como funciones propias. El campo `pin` guarda un
# objeto Pin de verdad: self.pin.on() funciona.

from machine import Pin
import time


class Led:
    def __init__(self, pin):
        self.pin = pin
        self.estado = 0
        self.veces = 0

    def encender(self):
        self.pin.on()
        self.estado = 1

    def apagar(self):
        self.pin.off()
        self.estado = 0

    def alternar(self):
        if self.estado:
            self.apagar()
        else:
            self.encender()
        self.veces += 1


class Contador:
    def __init__(self, limite):
        self.limite = limite
        self.valor = 0

    def avanzar(self):
        self.valor += 1
        if self.valor >= self.limite:
            self.valor = 0
            return 1
        return 0


rojo = Led(Pin("RB0", Pin.OUT))
verde = Led(Pin("RB1", Pin.OUT))
cuenta = Contador(10)

while True:
    rojo.alternar()
    if cuenta.avanzar():
        verde.alternar()
    time.sleep_ms(250)
