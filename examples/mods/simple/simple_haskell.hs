module Main where
main :: IO ()
main = interact (const "{\"status\":\"ready\",\"module\":\"simple_haskell\"}\n")
