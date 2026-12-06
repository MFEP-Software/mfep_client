module Main where
import Protocol (reply)
main :: IO ()
main = interact (const (reply ++ "\n"))
